use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[cfg(any(windows, test))]
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(any(windows, test))]
use std::time::Duration;

const GIB: u64 = 1 << 30;
// Settings > Performance > End idle background processes after: 0 is Off.
const IDLE_MINUTES: [u64; 4] = [0, 30, 60, 240];
const IDLE_DEFAULT: u64 = 60;
#[cfg(windows)]
const IDLE_SWEEP: Duration = Duration::from_secs(60);
// A background process under this share of the machine's CPU for a whole sweep counts as idle.
#[cfg(windows)]
const IDLE_CPU_PCT: f64 = 0.5;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Light,
    #[default]
    Balanced,
    Performance,
    Custom,
}

// Settings > Performance: whether the limits are shared by all of Deck or given to each chat's process tree.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    #[default]
    All,
    Chat,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Budget {
    pub(crate) cpu: i64,
    pub(crate) ram: i64,
    pub(crate) gpu: i64,
    pub(crate) parallel: i64,
}

pub(crate) const LIGHT: Budget = Budget { cpu: 10, ram: 10, gpu: 0, parallel: 1 };
pub(crate) const BALANCED: Budget = Budget { cpu: 40, ram: 40, gpu: 30, parallel: 3 };
pub(crate) const PERFORMANCE: Budget = Budget { cpu: 90, ram: 85, gpu: 90, parallel: 0 };

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
struct Config {
    mode: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom: Option<Budget>,
    idle_minutes: u64,
    scope: Scope,
}

impl Default for Config {
    fn default() -> Self { Self { mode: Mode::default(), custom: None, idle_minutes: IDLE_DEFAULT, scope: Scope::default() } }
}

impl Config {
    fn load(file: &Path) -> Self {
        let data = crate::accounts::read_json(file, Value::Null);
        let custom = serde_json::from_value(data["custom"].clone()).ok();
        let mode = serde_json::from_value(data["mode"].clone()).unwrap_or_default();
        let mode = if mode == Mode::Custom && custom.is_none() { Mode::Balanced } else { mode };
        let idle_minutes = data["idle_minutes"].as_u64().filter(|minutes| IDLE_MINUTES.contains(minutes)).unwrap_or(IDLE_DEFAULT);
        let scope = serde_json::from_value(data["scope"].clone()).unwrap_or_default();
        Self { mode, custom, idle_minutes, scope }
    }

    fn budget(self) -> Budget {
        match self.mode {
            Mode::Light => LIGHT,
            Mode::Balanced => BALANCED,
            Mode::Performance => PERFORMANCE,
            Mode::Custom => self.custom.unwrap_or(BALANCED),
        }
    }

    fn cpu_rate(self, cores: u32) -> u32 {
        if self.mode == Mode::Performance && cores > 1 {
            return (10_000 - 10_000u32.div_ceil(cores)).min(9000);
        }
        self.budget().cpu.saturating_mul(100).clamp(1, 10_000) as u32
    }

    fn effective(self, cores: u32, ram_bytes: u64) -> Value {
        let mut budget = budget_json(self.budget(), self.mode);
        budget["mode"] = json!(self.mode);
        if self.mode == Mode::Performance {
            budget["cpu"] = json!(f64::from(self.cpu_rate(cores)) / 100.0);
            if ram_bytes != 0 {
                let cap = (u128::from(ram_bytes) * 85 / 100) as u64;
                budget["ram"] = json!(cap.min(ram_bytes.saturating_sub(2 * GIB)) as f64 * 100.0 / ram_bytes as f64);
            }
        }
        budget
    }
}

fn budget_json(budget: Budget, mode: Mode) -> Value {
    let mut data = json!(budget);
    data["priority"] = json!(if mode == Mode::Light { "below_normal" } else { "normal" });
    data
}

fn validate(mode: &str, custom: Option<Budget>, saved: Option<Budget>) -> Result<Config, String> {
    let mode = serde_json::from_value(json!(mode)).map_err(|_| crate::i18n::t("error.invalid-performance-mode", &[]))?;
    let valid = |custom: Budget| {
        [custom.cpu, custom.ram].into_iter().all(|value| (1..=100).contains(&value))
            && (0..=100).contains(&custom.gpu) && (0..=32).contains(&custom.parallel)
    };
    if custom.is_some_and(|b| !valid(b)) {
        return Err(crate::i18n::t("error.invalid-performance-budget", &[]));
    }
    let custom = custom.or(saved);
    if mode == Mode::Custom && !custom.is_some_and(valid) {
        return Err(crate::i18n::t("error.custom-performance-needs-budgets", &[]));
    }
    Ok(Config { mode, custom, ..Config::default() })
}

fn config_path() -> Result<PathBuf, String> {
    std::env::home_dir().map(|home| home.join(".frugal").join("performance.json"))
        .ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))
}

fn config() -> Config {
    config_path().map_or_else(|_| Config::default(), |file| Config::load(&file))
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
pub(crate) struct Limits {
    cpu_rate: u32,
    light: bool,
    // D3DKMT_SCHEDULINGPRIORITYCLASS: 0 idle, 1 below normal, 2 normal.
    gpu_class: u8,
    #[serde(default)]
    per_chat: bool,
}

impl Limits {
    pub(crate) fn valid(self) -> bool { (1..=10_000).contains(&self.cpu_rate) && self.gpu_class <= 2 }
}

fn gpu_class(gpu: i64) -> u8 {
    match gpu {
        ..=0 => 0,
        1..=49 => 1,
        _ => 2,
    }
}

pub(crate) fn limits() -> Limits {
    let config = config();
    Limits { cpu_rate: config.cpu_rate(platform::cores()), light: config.mode == Mode::Light, gpu_class: gpu_class(config.budget().gpu),
        per_chat: config.scope == Scope::Chat }
}

// The CPU rate of (the parent job, each chat job). Only one level is capped: a nested job's rate is a share of its parent's.
// Priority and GPU class are per process, and the Frugal plugin counts RAM and parallel commands per chat.
#[cfg(any(windows, test))]
fn cpu_caps(limits: Limits) -> (Option<u32>, Option<u32>) {
    if limits.per_chat { (None, Some(limits.cpu_rate)) } else { (Some(limits.cpu_rate), None) }
}

fn refresh(host: &crate::elevated::Host) {
    static REFRESH: Mutex<()> = Mutex::new(());
    let Ok(_refresh) = REFRESH.lock() else { return };
    let limits = limits();
    apply_limits(limits);
    host.apply_limits(limits);
}

#[cfg(windows)]
pub(crate) fn watch(app: tauri::AppHandle) {
    use tauri::Manager;
    let watched = app.clone();
    refresh(&app.state::<crate::elevated::Host>());
    if let Err(error) = std::thread::Builder::new().spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        refresh(&watched.state::<crate::elevated::Host>());
    }) {
        crate::debug_log!("procs", "Could not watch performance settings: {error}");
    }
    sweep_idle(move || {
        app.state::<crate::chat::Chats>().end_idle();
        true
    });
}

#[cfg(not(windows))]
pub(crate) fn watch(_: tauri::AppHandle) {}

#[cfg(windows)]
fn idle_after() -> Option<Duration> {
    let minutes = config().idle_minutes;
    (minutes != 0).then(|| Duration::from_secs(minutes * 60))
}

// Every IDLE_SWEEP, `sweep` calls Job::end_idle on its jobs; the thread stops once it returns false.
#[cfg(windows)]
pub(crate) fn sweep_idle(sweep: impl Fn() -> bool + Send + 'static) {
    if let Err(error) = std::thread::Builder::new().spawn(move || while { std::thread::sleep(IDLE_SWEEP); sweep() } {}) {
        crate::debug_log!("procs", "Could not start the idle process sweep: {error}");
    }
}

// What tool calls started: shells and everything under them. Kept: the chat root, Claude, conhost, MCP servers
// (a non-shell process whose parent is the chat root or Claude) and everything under those, delegated work included.
// Rows are (pid, ppid, name, is_chat).
#[cfg(any(windows, test))]
fn background(rows: &[(u32, u32, &str, bool)]) -> HashSet<u32> {
    let by_pid: HashMap<u32, (u32, &str, bool)> = rows.iter().map(|&(pid, ppid, name, chat)| (pid, (ppid, name, chat))).collect();
    let any = |name: &str, names: &[&str]| names.iter().any(|known| name.eq_ignore_ascii_case(known));
    let shell = |name| any(name, &["bash.exe", "sh.exe", "cmd.exe", "powershell.exe", "pwsh.exe"]);
    let claude = |name| any(name, &["claude", "claude.exe"]);
    let under_mcp = |mut pid: u32| {
        let mut seen = HashSet::new();
        while let Some(&(ppid, name, _)) = by_pid.get(&pid).filter(|_| seen.insert(pid)) {
            // The chat root counts as Claude: an npm install runs it as node.exe.
            if !shell(name) && by_pid.get(&ppid).is_some_and(|&(_, parent, chat)| chat || claude(parent)) {
                return true;
            }
            pid = ppid;
        }
        false
    };
    rows.iter().filter(|&&(pid, _, name, chat)| !chat && !claude(name) && !any(name, &["conhost.exe"]) && !under_mcp(pid))
        .map(|&(pid, ..)| pid).collect()
}

#[cfg(any(windows, test))]
fn cpu_pct(previous: u64, current: u64, elapsed: Duration, cores: u32) -> f64 {
    if elapsed.is_zero() || cores == 0 {
        return 0.0;
    }
    (current.saturating_sub(previous) as f64 / (elapsed.as_secs_f64() * 100_000.0 * f64::from(cores))).min(100.0)
}

#[tauri::command]
pub fn perf_get() -> Value {
    let config = config();
    json!({
        "mode": config.mode, "custom": config.custom,
        "presets": {
            "light": budget_json(LIGHT, Mode::Light),
            "balanced": budget_json(BALANCED, Mode::Balanced),
            "performance": budget_json(PERFORMANCE, Mode::Performance),
        },
        "effective": config.effective(platform::cores(), platform::ram_bytes()),
        "idle_minutes": config.idle_minutes,
        "scope": config.scope,
    })
}

#[tauri::command]
pub fn perf_set(mode: String, custom: Option<Budget>, host: tauri::State<crate::elevated::Host>) -> Result<Value, String> {
    save(|saved| Ok(Config { idle_minutes: saved.idle_minutes, scope: saved.scope, ..validate(&mode, custom, saved.custom)? }))?;
    refresh(&host);
    Ok(perf_get())
}

#[tauri::command]
pub fn perf_set_scope(scope: String, host: tauri::State<crate::elevated::Host>) -> Result<Value, String> {
    let scope: Scope = serde_json::from_value(json!(scope)).map_err(|_| crate::i18n::t("error.invalid-performance-mode", &[]))?;
    save(|saved| Ok(Config { scope, ..saved }))?;
    refresh(&host);
    Ok(perf_get())
}

#[tauri::command]
pub fn perf_set_idle(minutes: u64) -> Result<Value, String> {
    if !IDLE_MINUTES.contains(&minutes) {
        return Err(crate::i18n::t("error.invalid-idle-minutes", &[]));
    }
    save(|saved| Ok(Config { idle_minutes: minutes, ..saved }))?;
    Ok(perf_get())
}

// Writes the performance file atomically; `change` gets the saved config under the write lock.
fn save(change: impl FnOnce(Config) -> Result<Config, String>) -> Result<(), String> {
    use std::io::Write;
    static WRITE: Mutex<()> = Mutex::new(());
    let _write = WRITE.lock().map_err(|error| error.to_string())?;
    let file = config_path()?;
    let config = change(Config::load(&file))?;
    let bytes = serde_json::to_vec_pretty(&config).map_err(|error| error.to_string())?;
    let folder = file.parent().ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?;
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
    let temp = folder.join(format!("performance-{:016x}.tmp", u64::from_ne_bytes(nonce)));
    let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)
        .map_err(|error| error.to_string())?;
    let result = output.write_all(&bytes).and_then(|()| output.sync_all());
    drop(output);
    if let Err(error) = result.and_then(|()| std::fs::rename(&temp, &file)) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.to_string());
    }
    Ok(())
}

#[tauri::command]
pub fn perf_machine() -> Value {
    // "cores" counts logical processors; "physical_cores" is 0 and the names null when unknown.
    json!({ "cpu": platform::cpu_name(), "physical_cores": platform::physical_cores(), "cores": platform::cores(),
        "ram_bytes": platform::ram_bytes(), "ram_kind": platform::ram_kind(), "gpus": platform::gpus() })
}

// What "Suggest for this PC" looks at: the machine, free space on the system drive, the names of the biggest running programs and installed games. No paths.
#[tauri::command]
pub async fn perf_profile() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut profile = perf_machine();
        profile["disk_free_bytes"] = json!(platform::disk_free_bytes());
        profile["programs"] = json!(platform::top_programs(15));
        profile["games"] = json!(installed_games());
        profile
    }).await.map_err(|error| error.to_string())
}

// Values of `"key" "value"` lines in Valve's KeyValues text (libraryfolders.vdf, appmanifest_*.acf).
fn vdf_values(text: &str, key: &str) -> Vec<String> {
    text.lines().filter_map(|line| {
        let (field, value) = line.trim_start().strip_prefix('"')?.split_once('"')?;
        if !field.eq_ignore_ascii_case(key) { return None; }
        let mut chars = value.trim_start().strip_prefix('"')?.chars().peekable();
        let mut decoded = String::new();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => return Some(decoded),
                '\\' if matches!(chars.peek(), Some('"' | '\\')) => decoded.push(chars.next().unwrap()),
                _ => decoded.push(ch),
            }
        }
        None
    }).collect()
}

fn is_game(name: &str) -> bool {
    const TOOLS: [&str; 8] = ["redistributable", "runtime", "proton", "sdk", "dedicated server", "steamvr", "soundtrack", "launcher"];
    let lower = name.to_lowercase();
    !name.trim().is_empty() && !TOOLS.iter().any(|tool| lower.contains(tool))
}

fn installed_games() -> Vec<String> {
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let files = |folder: &Path, test: &dyn Fn(&str) -> bool| -> Vec<PathBuf> {
        std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path())
            .filter(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(test)).collect()
    };
    let mut games = Vec::new();
    let steam = platform::steam_folder()
        .or_else(|| std::env::var_os("ProgramFiles(x86)").map(|folder| PathBuf::from(folder).join("Steam")));
    if let Some(steam) = steam {
        let mut libraries = vdf_values(&read(&steam.join("steamapps").join("libraryfolders.vdf")), "path");
        libraries.push(steam.to_string_lossy().into_owned());
        libraries.sort_by_key(|library| library.to_lowercase());
        libraries.dedup_by_key(|library| library.to_lowercase());
        for library in libraries {
            for manifest in files(&Path::new(&library).join("steamapps"), &|name| name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                games.extend(vdf_values(&read(&manifest), "name").into_iter().take(1));
            }
        }
    }
    if let Some(data) = std::env::var_os("ProgramData") {
        let manifests = PathBuf::from(data).join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests");
        for item in files(&manifests, &|name| name.ends_with(".item")) {
            let item = crate::accounts::read_json(&item, Value::Null);
            if item["bIsIncompleteInstall"] != true
                && item["AppCategories"].as_array().is_none_or(|list| list.iter().any(|category| category == "games")) {
                games.extend(item["DisplayName"].as_str().map(str::to_owned));
            }
        }
    }
    games.retain(|name| is_game(name));
    games.sort_by_key(|name| name.to_lowercase());
    games.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    games
}

pub(crate) use platform::{apply_limits, Job};

// The memory type and configured speed, such as "DDR5-6000", from Windows' raw SMBIOS table: an 8-byte header
// whose last four bytes are the length, then structures of formatted bytes followed by strings ended by two NULs.
// The first populated Memory Device (type 17) of a known type answers; None when none does.
#[cfg(any(windows, test))]
fn memory_kind(table: &[u8]) -> Option<String> {
    let length = u32::from_le_bytes(table.get(4..8)?.try_into().ok()?) as usize;
    let mut rest = table.get(8..)?;
    rest = &rest[..length.min(rest.len())];
    while rest.len() >= 4 && rest[0] != 127 {
        let size = usize::from(rest[1]);
        let Some(entry) = rest.get(..size).filter(|_| size >= 4) else { break };
        let word = |at: usize| entry.get(at..at + 2).map_or(0, |b| u32::from(u16::from_le_bytes([b[0], b[1]])));
        let dword = |at: usize| entry.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 0x7fff_ffff);
        // Size 0 is an empty slot.
        if entry[0] == 17 && word(0x0c) != 0 {
            let kind = entry.get(0x12).and_then(|kind| match kind {
                0x12 => Some("DDR"), 0x13 => Some("DDR2"), 0x18 => Some("DDR3"), 0x1a => Some("DDR4"),
                0x1b => Some("LPDDR"), 0x1c => Some("LPDDR2"), 0x1d => Some("LPDDR3"), 0x1e => Some("LPDDR4"),
                0x22 => Some("DDR5"), 0x23 => Some("LPDDR5"), _ => None,
            });
            if let Some(kind) = kind {
                // 0xFFFF sends the reader to the 32-bit field; the configured speed beats the rated one.
                let speed = |short: usize, long: usize| match word(short) { 0xffff => dword(long), speed => speed };
                let speed = Some(speed(0x20, 0x58)).filter(|&speed| speed != 0).unwrap_or_else(|| speed(0x15, 0x54));
                return Some(if speed == 0 { kind.to_owned() } else { format!("{kind}-{speed}") });
            }
        }
        let Some(end) = rest[size..].windows(2).position(|pair| pair == [0, 0]) else { break };
        rest = &rest[size + end + 2..];
    }
    None
}

// The registry's processor name without trademark marks, the core count suffix or padding.
#[cfg(any(windows, test))]
fn cpu_label(name: &str) -> Option<String> {
    let name = name.replace("(R)", "").replace("(TM)", "");
    let mut words: Vec<&str> = name.split_whitespace().collect();
    if words.last() == Some(&"Processor") && words.len() > 1 && words[words.len() - 2].ends_with("-Core") {
        words.truncate(words.len() - 2);
    }
    Some(words.join(" ")).filter(|name| !name.is_empty())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::{Arc, Once, OnceLock, Weak};
    use std::time::Instant;
    use windows::core::{s, w, BOOL, GUID, HRESULT, Interface, PCWSTR, Type};
    use windows::Win32::Foundation::{FreeLibrary, ERROR_MORE_DATA, FILETIME, HANDLE, LUID, NTSTATUS, UNICODE_STRING};
    use windows::Win32::Graphics::{DXCore, Dxgi};
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::JobObjects::*;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows::Win32::System::Performance::*;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, GetSystemFirmwareTable, GlobalMemoryStatusEx, RelationProcessorCore, MEMORYSTATUSEX, RSMB,
    };
    use windows::Win32::System::Threading::*;

    pub fn cores() -> u32 {
        unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1)
    }

    pub fn ram_bytes() -> u64 {
        let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut memory) }.map_or(0, |()| memory.ullTotalPhys)
    }

    // Free bytes on the system drive; 0 when unknown.
    pub fn disk_free_bytes() -> u64 {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let wide: Vec<u16> = std::ffi::OsStr::new(&format!("{drive}/")).encode_wide().chain([0]).collect();
        let mut free = 0;
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }.map_or(0, |()| free)
    }

    fn wide_text(text: &[u16]) -> String {
        String::from_utf16_lossy(text.split(|&ch| ch == 0).next().unwrap_or_default())
    }

    pub fn cpu_name() -> Option<String> {
        use windows::Win32::UI::Shell::{SHRegGetValueFromHKCUHKLM, SRRF_RT_REG_SZ};
        let mut name = [0u16; 260];
        let mut bytes = size_of_val(&name) as u32;
        unsafe {
            SHRegGetValueFromHKCUHKLM(w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"), w!("ProcessorNameString"),
                SRRF_RT_REG_SZ as i32, None, Some(name.as_mut_ptr().cast()), Some(&mut bytes))
        }.ok().ok()?;
        cpu_label(&wide_text(&name))
    }

    // 0 when Windows cannot tell. Each record is one core and starts with its relationship and its size, both u32.
    pub fn physical_cores() -> u32 {
        let mut bytes = 0u32;
        let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut bytes) };
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buffer.as_mut_ptr().cast()), &mut bytes) }.is_err() {
            return 0;
        }
        let data: Vec<u8> = buffer.iter().flat_map(|word| word.to_le_bytes()).take(bytes as usize).collect();
        let (mut at, mut cores) = (0, 0);
        while let Some(size) = data.get(at + 4..at + 8).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).filter(|&size| size > 0) {
            at += size;
            cores += 1;
        }
        cores
    }

    pub fn ram_kind() -> Option<String> {
        let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
        let mut table = vec![0u8; size as usize];
        let read = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut table)) };
        memory_kind(table.get(..read as usize)?)
    }

    fn dxcore_factory() -> Option<DXCore::IDXCoreAdapterFactory> {
        type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
        static CREATE: OnceLock<Option<CreateFactory>> = OnceLock::new();
        // DXCore is absent on older Windows 10 builds. Keep the system DLL loaded if available.
        let create = (*CREATE.get_or_init(|| {
            let module = unsafe { LoadLibraryExW(w!("dxcore.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
            match unsafe { GetProcAddress(module, s!("DXCoreCreateAdapterFactory")) } {
                Some(proc) => Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFactory>(proc) }),
                None => {
                    let _ = unsafe { FreeLibrary(module) };
                    None
                }
            }
        }))?;
        let mut factory = std::ptr::null_mut();
        unsafe { create(&DXCore::IDXCoreAdapterFactory::IID, &mut factory).and_then(|| Type::from_abi(factory)) }.ok()
    }

    fn adapters() -> Vec<(LUID, Value)> {
        let Ok(factory) = (unsafe { Dxgi::CreateDXGIFactory1::<Dxgi::IDXGIFactory1>() }) else { return Vec::new() };
        let Some(core) = dxcore_factory() else { return Vec::new() };
        (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()).filter_map(|adapter| {
            let desc = unsafe { adapter.GetDesc1() }.ok()?;
            if desc.Flags & Dxgi::DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || (desc.DedicatedVideoMemory as u64) < GIB {
                return None;
            }
            let adapter = unsafe { core.GetAdapterByLuid::<DXCore::IDXCoreAdapter>(&desc.AdapterLuid) }.ok()?;
            let mut integrated = 1u8;
            unsafe { adapter.GetProperty(DXCore::IsIntegrated, size_of::<u8>(), (&mut integrated as *mut u8).cast()) }.ok()?;
            (integrated == 0).then(|| (desc.AdapterLuid, json!({
                "name": wide_text(&desc.Description), "vram_bytes": desc.DedicatedVideoMemory,
            })))
        }).collect()
    }

    pub fn gpus() -> Vec<Value> {
        adapters().into_iter().map(|(_, desc)| desc).collect()
    }

    pub fn steam_folder() -> Option<PathBuf> {
        use windows::Win32::UI::Shell::{SHRegGetValueFromHKCUHKLM, SRRF_RT_REG_SZ};
        let mut path = [0u16; 260];
        let mut bytes = size_of_val(&path) as u32;
        unsafe {
            SHRegGetValueFromHKCUHKLM(w!(r"Software\Valve\Steam"), w!("SteamPath"),
                SRRF_RT_REG_SZ as i32, None, Some(path.as_mut_ptr().cast()), Some(&mut bytes))
        }.ok().ok()?;
        let path = PathBuf::from(wide_text(&path));
        path.is_absolute().then_some(path)
    }

    fn raw(handle: &OwnedHandle) -> HANDLE { HANDLE(handle.as_raw_handle()) }

    fn set_info<T>(job: &OwnedHandle, class: JOBOBJECTINFOCLASS, info: &T) -> windows::core::Result<()> {
        unsafe { SetInformationJobObject(raw(job), class, (info as *const T).cast(), size_of::<T>() as u32) }
    }

    fn set_priority(job: &OwnedHandle, priority: Option<PROCESS_CREATION_FLAGS>) -> windows::core::Result<()> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(priority) = priority {
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PRIORITY_CLASS;
            info.BasicLimitInformation.PriorityClass = priority.0;
        }
        set_info(job, JobObjectExtendedLimitInformation, &info)
    }

    // None lifts the cap. Only call it with None on a job that has one: Windows rejects lifting a cap never set.
    fn set_cpu(job: &OwnedHandle, rate: Option<u32>) -> windows::core::Result<()> {
        let info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: rate.map_or_else(Default::default, |_| JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP),
            Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 { CpuRate: rate.unwrap_or(0) },
        };
        set_info(job, JobObjectCpuRateControlInformation, &info)
    }

    // The limits in effect and each chat job with the CPU rate it has. A job joins under the same lock, so it misses no change.
    struct ChatCaps {
        limits: Option<Limits>,
        jobs: Vec<(Weak<OwnedHandle>, Option<u32>)>,
    }

    static CHATS: Mutex<ChatCaps> = Mutex::new(ChatCaps { limits: None, jobs: Vec::new() });

    impl ChatCaps {
        fn cap(&mut self, rate: Option<u32>) {
            self.jobs.retain_mut(|(job, applied)| {
                let Some(job) = job.upgrade() else { return false };
                if *applied != rate {
                    match set_cpu(&job, rate) {
                        Ok(()) => *applied = rate,
                        Err(error) => log_once(&LIMIT_ERROR, "Could not update process job limits", &error),
                    }
                }
                true
            });
        }
    }

    fn create_job() -> windows::core::Result<OwnedHandle> {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }?;
        // CreateJobObjectW returns a new, non-inheritable handle.
        let job = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        set_priority(&job, None)?;
        Ok(job)
    }

    fn log_once(once: &Once, message: &str, error: &impl std::fmt::Display) {
        once.call_once(|| {
            let message = format!("{message}: {error}");
            if std::env::args_os().nth(1).is_some_and(|arg| arg == crate::elevated::FLAG) {
                crate::elevated::log(&message);
            } else {
                crate::debug::write("procs", &message);
            }
        });
    }

    static ASSIGN_ERROR: Once = Once::new();
    static LIMIT_ERROR: Once = Once::new();
    static TERMINATE_ERROR: Once = Once::new();
    static GPU_ERROR: Once = Once::new();
    static PARENT: OnceLock<Option<Parent>> = OnceLock::new();

    struct Parent {
        job: OwnedHandle,
        applied: Mutex<Option<Limits>>,
        // (pid, class) pairs already set, so each process is set once per class.
        gpu_set: Mutex<HashSet<(u32, u8)>>,
    }

    impl Parent {
        fn apply(&self, limits: Limits) -> windows::core::Result<()> {
            let Ok(mut applied) = self.applied.lock() else { return Ok(()) };
            if *applied == Some(limits) {
                return Ok(());
            }
            // Set both independently so an unsupported CPU cap does not disable ownership or priority.
            let rate = cpu_caps(limits).0;
            let capped = applied.is_some_and(|previous| cpu_caps(previous).0.is_some());
            let cpu_result = if rate.is_some() || capped { set_cpu(&self.job, rate) } else { Ok(()) };
            let priority_result = if limits.light {
                set_priority(&self.job, Some(BELOW_NORMAL_PRIORITY_CLASS))
            } else {
                // Removing the limit leaves existing processes at their last assigned priority.
                set_priority(&self.job, Some(NORMAL_PRIORITY_CLASS)).and_then(|()| set_priority(&self.job, None))
            };
            cpu_result.and(priority_result)?;
            *applied = Some(limits);
            Ok(())
        }

        // GPU scheduling priority is per process, so new chat processes are swept on every refresh.
        fn sweep_gpu(&self, class: u8) {
            let Ok(mut set) = self.gpu_set.lock() else { return };
            let pids = match job_pids(raw(&self.job)) {
                Ok(pids) => pids,
                Err(error) => return log_once(&GPU_ERROR, "Could not list the parent job processes", &error),
            };
            set.retain(|&(pid, set_class)| set_class == class && pids.contains(&pid));
            for pid in pids {
                if set.contains(&(pid, class)) {
                    continue;
                }
                match self.set_gpu_class(pid, class) {
                    Ok(()) => { set.insert((pid, class)); }
                    Err(error) => log_once(&GPU_ERROR, "Could not set the GPU scheduling priority", &error),
                }
            }
        }

        fn set_gpu_class(&self, pid: u32, class: u8) -> Result<(), String> {
            use windows::Wdk::Graphics::Direct3D::{D3DKMTSetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS};
            let process = unsafe { OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                .map_err(|error| error.to_string())?;
            let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
            // Recheck the opened object so PID reuse cannot lower an unrelated process.
            let mut member = BOOL::default();
            unsafe { IsProcessInJob(raw(&process), Some(raw(&self.job)), &mut member) }.map_err(|error| error.to_string())?;
            if !member.as_bool() {
                return Err(format!("process {pid} left the job"));
            }
            let status = unsafe { D3DKMTSetProcessSchedulingPriorityClass(raw(&process), D3DKMT_SCHEDULINGPRIORITYCLASS(class.into())) };
            if status.0 < 0 {
                return Err(format!("NTSTATUS 0x{:08x}", status.0));
            }
            Ok(())
        }
    }

    pub(crate) fn apply_limits(limits: Limits) {
        let Ok(mut chats) = CHATS.lock() else { return };
        chats.limits = Some(limits);
        let each = cpu_caps(limits).1;
        // Lift one level's cap before setting the other's.
        if each.is_none() {
            chats.cap(None);
        }
        if let Some(parent) = parent() {
            if let Err(error) = parent.apply(limits) {
                log_once(&LIMIT_ERROR, "Could not update process job limits", &error);
            }
            parent.sweep_gpu(limits.gpu_class);
        }
        if each.is_some() {
            chats.cap(each);
        }
    }

    fn parent() -> Option<&'static Parent> {
        PARENT.get_or_init(|| {
            let job = match create_job() {
                Ok(job) => job,
                Err(error) => {
                    log_once(&ASSIGN_ERROR, "Could not create the parent process job", &error);
                    return None;
                }
            };
            Some(Parent { job, applied: Mutex::new(None), gpu_set: Mutex::new(HashSet::new()) })
        }).as_ref()
    }

    #[derive(Default)]
    struct CpuSample {
        at: Option<Instant>,
        times: HashMap<u32, (u64, u64)>,
    }

    pub struct Job {
        handle: Arc<OwnedHandle>,
        root_pid: u32,
        cpu: CpuSample,
        gpu: Option<Option<GpuQuery>>,
        // The idle sweep's own sample, apart from the details panel's: when it last ran and, per (pid, start),
        // the CPU ticks then and since when the process stayed under IDLE_CPU_PCT.
        idle_at: Option<Instant>,
        idle: HashMap<(u32, u64), (u64, Option<Instant>)>,
    }

    impl Job {
        pub fn new() -> Option<Self> {
            let _ = parent();
            match create_job() {
                Ok(handle) => Some(Self { handle: Arc::new(handle), root_pid: 0, cpu: CpuSample::default(), gpu: None, idle_at: None, idle: HashMap::new() }),
                Err(error) => {
                    log_once(&ASSIGN_ERROR, "Could not create the chat process job", &error);
                    None
                }
            }
        }

        pub fn attach(mut self, child: &dyn portable_pty::Child) -> Option<Self> {
            let Some(process) = child.as_raw_handle().map(HANDLE) else {
                log_once(&ASSIGN_ERROR, "Could not assign the chat process job", &"PTY child handle unavailable");
                return None;
            };
            if let Some(parent) = parent() {
                if let Err(error) = unsafe { AssignProcessToJobObject(raw(&parent.job), process) } {
                    log_once(&ASSIGN_ERROR, "Could not assign the parent process job", &error);
                }
            }
            match unsafe { AssignProcessToJobObject(raw(&self.handle), process) } {
                Ok(()) => {
                    self.root_pid = unsafe { GetProcessId(process) };
                    if let Ok(mut chats) = CHATS.lock() {
                        let each = chats.limits.and_then(|limits| cpu_caps(limits).1);
                        chats.jobs.push((Arc::downgrade(&self.handle), None));
                        chats.cap(each);
                    }
                    Some(self)
                }
                Err(error) => {
                    log_once(&ASSIGN_ERROR, "Could not assign the chat process job", &error);
                    None
                }
            }
        }

        fn terminate_processes(&self) -> bool {
            match unsafe { TerminateJobObject(raw(&self.handle), 1) } {
                Ok(()) => true,
                Err(error) => {
                    log_once(&TERMINATE_ERROR, "Could not terminate the chat process job", &error);
                    false
                }
            }
        }

        pub fn terminate(self) -> bool {
            // Drop closes the handle even if explicit termination fails.
            self.terminate_processes()
        }

        fn pids(&self) -> windows::core::Result<Vec<u32>> { job_pids(raw(&self.handle)) }

        fn contains(&self, process: HANDLE) -> windows::core::Result<bool> {
            let mut member = BOOL::default();
            unsafe { IsProcessInJob(process, Some(raw(&self.handle)), &mut member) }?;
            Ok(member.as_bool())
        }

        pub fn kill(&self, pid: u32, started_ms: Option<u64>) -> Result<Value, String> {
            if pid == self.root_pid {
                return Err(crate::i18n::t("error.invalid-pid", &[]));
            }
            let outside = || crate::i18n::t("error.pid-not-in-chat", &[]);
            if pid == 0 || !self.pids().map_err(|error| error.to_string())?.contains(&pid) {
                return Err(outside());
            }
            let process = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                .map_err(|error| error.to_string())?;
            let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
            // Recheck the opened object so PID reuse between enumeration and OpenProcess cannot kill an unrelated process.
            if !self.contains(raw(&process)).map_err(|error| error.to_string())? {
                return Err(outside());
            }
            if started_ms.is_some_and(|ms| ms == 0 || process_times(raw(&process)).map(|(start, _)| unix_ms(start)) != Some(ms)) {
                return Err(outside());
            }
            unsafe { TerminateProcess(raw(&process), 1) }.map_err(|error| error.to_string())?;
            Ok(json!({"ok": true}))
        }

        fn background(&self, pids: &[u32], metadata: &HashMap<u32, (u32, String)>) -> HashSet<u32> {
            let rows: Vec<_> = pids.iter().map(|&pid| {
                let (ppid, name) = metadata.get(&pid).map_or((0, ""), |(ppid, name)| (*ppid, name.as_str()));
                (pid, ppid, name, pid == self.root_pid)
            }).collect();
            background(&rows)
        }

        // Ends background processes that stayed under IDLE_CPU_PCT for the configured time, through kill's checks.
        pub fn end_idle(&mut self) {
            let now = Instant::now();
            let (Some(after), Some(previous)) = (idle_after(), self.idle_at.replace(now)) else {
                self.idle.clear();
                return;
            };
            let Ok(pids) = self.pids() else { return };
            let cores = cores();
            let metadata = process_metadata();
            let mut idle = HashMap::new();
            let mut due = HashMap::new();
            for pid in self.background(&pids, &metadata) {
                let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { continue };
                let process = unsafe { OwnedHandle::from_raw_handle(handle.0) };
                if !self.contains(raw(&process)).unwrap_or(false) {
                    continue;
                }
                let Some((started, ticks)) = process_times(raw(&process)) else { continue };
                let since = self.idle.get(&(pid, started)).and_then(|&(last, since)| {
                    (cpu_pct(last, ticks, now.duration_since(previous), cores) < IDLE_CPU_PCT).then(|| since.unwrap_or(previous))
                });
                if since.is_some_and(|since| now.duration_since(since) >= after) {
                    due.insert(pid, started);
                }
                idle.insert((pid, started), (ticks, since));
            }
            // A shell waiting on a busy child, or on Claude it started, uses no CPU itself: keep every ancestor of a process that is not due.
            let mut kept = HashSet::new();
            for &pid in pids.iter().filter(|pid| !due.contains_key(pid)) {
                let mut pid = metadata.get(&pid).map_or(0, |&(ppid, _)| ppid);
                while due.contains_key(&pid) && kept.insert(pid) {
                    pid = metadata.get(&pid).map_or(0, |&(ppid, _)| ppid);
                }
            }
            for (&pid, &started) in due.iter().filter(|(pid, _)| !kept.contains(*pid)) {
                match self.kill(pid, Some(unix_ms(started))) {
                    Ok(_) => crate::debug_log!("procs", "Ended idle background process {pid}"),
                    Err(error) => crate::debug_log!("procs", "Could not end idle background process {pid}: {error}"),
                }
            }
            self.idle = idle;
        }

        pub fn processes(&mut self) -> Result<Value, String> {
            let pids = self.pids().map_err(|error| error.to_string())?;
            let metadata = process_metadata();
            let background = self.background(&pids, &metadata);
            let gpu = if let Some(gpu) = &mut self.gpu {
                gpu.as_mut().and_then(GpuQuery::sample)
            } else {
                self.gpu = Some(GpuQuery::open());
                None
            };
            let now = Instant::now();
            let elapsed = self.cpu.at.map_or(Duration::ZERO, |at| now.duration_since(at));
            let cores = cores();
            let mut times = HashMap::new();
            let mut processes = Vec::new();
            let (mut cpu_total, mut ram_total, mut gpu_total) = (0.0, 0u64, 0.0);
            let mut gpu_valid = gpu.is_some();
            for pid in pids {
                let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { continue };
                let process = unsafe { OwnedHandle::from_raw_handle(handle.0) };
                let process = raw(&process);
                if !self.contains(process).unwrap_or(false) {
                    continue;
                }
                let (ppid, name) = metadata.get(&pid).map_or((0, ""), |(ppid, name)| (*ppid, name.as_str()));
                let (mut started_ms, mut cpu) = (0, 0.0);
                if let Some((started, ticks)) = process_times(process) {
                    started_ms = unix_ms(started);
                    if let Some(&(previous_start, previous_ticks)) = self.cpu.times.get(&pid) {
                        if previous_start == started {
                            cpu = cpu_pct(previous_ticks, ticks, elapsed, cores);
                        }
                    }
                    times.insert(pid, (started, ticks));
                }
                let mut memory = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
                let ram = if unsafe { K32GetProcessMemoryInfo(process, &mut memory, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) }.as_bool() {
                    memory.WorkingSetSize as u64
                } else { 0 };
                let mut row = json!({"pid": pid, "ppid": ppid, "name": name, "cmd": command_line(process),
                    "cpu_pct": cpu, "ram_bytes": ram, "started_ms": started_ms, "is_chat": pid == self.root_pid,
                    "background": background.contains(&pid)});
                if let Some(gpu) = &gpu {
                    match gpu.get(&pid).copied().unwrap_or(Some(0.0)) {
                        Some(pct) => {
                            row["gpu_pct"] = json!(pct);
                            gpu_total += pct;
                        }
                        None => gpu_valid = false,
                    }
                }
                processes.push(row);
                cpu_total += cpu;
                ram_total = ram_total.saturating_add(ram);
            }
            self.cpu = CpuSample { at: Some(now), times };
            let mut totals = json!({"cpu_pct": cpu_total, "ram_bytes": ram_total});
            if gpu_valid {
                totals["gpu_pct"] = json!(gpu_total);
            }
            Ok(json!({"processes": processes, "totals": totals}))
        }
    }

    // Real jobs: Windows must accept the order apply_limits uses on a chat nested in the parent job.
    #[cfg(test)]
    #[test]
    fn cpu_cap_moves_between_nested_jobs() {
        let (parent, chat) = (create_job().unwrap(), create_job().unwrap());
        let mut process = std::process::Command::new("cmd").args(["/c", "pause"])
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
        for job in [&parent, &chat] {
            unsafe { AssignProcessToJobObject(raw(job), HANDLE(process.as_raw_handle())) }.unwrap();
        }
        for (job, rate) in [(&parent, Some(4000)), (&parent, None), (&chat, Some(4000)), (&chat, Some(1000)), (&chat, None), (&parent, Some(4000))] {
            set_cpu(job, rate).unwrap();
        }
        process.kill().unwrap();
        process.wait().unwrap();
    }

    fn job_pids(job: HANDLE) -> windows::core::Result<Vec<u32>> {
        // The native header contains two DWORDs followed by a variable-length ULONG_PTR array.
        let header = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
        let mut data = vec![0usize; header + 16];
        loop {
            let bytes = (data.len() * size_of::<usize>()) as u32;
            let query = unsafe { QueryInformationJobObject(Some(job), JobObjectBasicProcessIdList,
                data.as_mut_ptr().cast(), bytes, None) };
            let assigned = data[0] as u32 as usize;
            // On 64-bit Windows the two little-endian DWORDs share the first word.
            let count = if header == 1 { (data[0] as u64 >> 32) as usize } else { data[1] };
            match query {
                Ok(()) if assigned == count && count <= data.len() - header => {
                    return Ok(data[header..header + count].iter().filter_map(|&pid| u32::try_from(pid).ok()).filter(|&pid| pid != 0).collect());
                }
                Ok(()) => {}
                Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() => {}
                Err(error) => return Err(error),
            }
            let words = data.len().saturating_mul(2).max(assigned.saturating_add(header));
            if words > u32::MAX as usize / size_of::<usize>() || data.try_reserve_exact(words - data.len()).is_err() {
                return Err(windows::core::Error::from_hresult(ERROR_MORE_DATA.to_hresult()));
            }
            data.resize(words, 0);
        }
    }

    fn process_metadata() -> HashMap<u32, (u32, String)> {
        let mut rows = HashMap::new();
        let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return rows };
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut result = unsafe { Process32FirstW(raw(&snapshot), &mut entry) };
        while result.is_ok() {
            rows.insert(entry.th32ProcessID, (entry.th32ParentProcessID, wide_text(&entry.szExeFile)));
            result = unsafe { Process32NextW(raw(&snapshot), &mut entry) };
        }
        rows
    }

    pub fn top_programs(count: usize) -> Vec<String> {
        let mut totals: HashMap<String, u64> = HashMap::new();
        for (pid, (_, name)) in process_metadata() {
            let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { continue };
            let process = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            let mut memory = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
            if unsafe { K32GetProcessMemoryInfo(raw(&process), &mut memory, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) }.as_bool() {
                *totals.entry(name).or_default() += memory.WorkingSetSize as u64;
            }
        }
        let mut totals: Vec<_> = totals.into_iter().collect();
        totals.sort_by(|a, b| b.1.cmp(&a.1));
        totals.into_iter().take(count).map(|(name, _)| name).collect()
    }

    fn unix_ms(ticks: u64) -> u64 {
        ticks.saturating_sub(116_444_736_000_000_000) / 10_000
    }

    fn process_times(process: HANDLE) -> Option<(u64, u64)> {
        let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(process, &mut start, &mut exit, &mut kernel, &mut user) }.ok()?;
        let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Some((ticks(start), ticks(kernel).saturating_add(ticks(user))))
    }

    fn command_line(process: HANDLE) -> String {
        // Same NT information class as the plugin. The result points into the caller's buffer.
        windows::core::link!("ntdll.dll" "system" fn NtQueryInformationProcess(process: HANDLE, class: u32,
            info: *mut c_void, bytes: u32, returned: *mut u32) -> NTSTATUS);
        const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
        #[repr(C)]
        struct CommandLine {
            header: UNICODE_STRING,
            text: [u16; 32_768],
        }
        let mut buffer = CommandLine { header: UNICODE_STRING::default(), text: [0; 32_768] };
        let mut bytes = 0;
        let status = unsafe { NtQueryInformationProcess(process, PROCESS_COMMAND_LINE_INFORMATION,
            (&mut buffer as *mut CommandLine).cast(), size_of::<CommandLine>() as u32, &mut bytes) };
        if status.0 < 0 || buffer.header.Length % 2 != 0 {
            return String::new();
        }
        let Some(offset) = (buffer.header.Buffer.0 as usize).checked_sub(buffer.text.as_ptr() as usize) else { return String::new() };
        let length = usize::from(buffer.header.Length);
        if offset % 2 != 0 || offset.saturating_add(length) > (bytes as usize).saturating_sub(size_of::<UNICODE_STRING>()) {
            return String::new();
        }
        buffer.text.get(offset / 2..offset / 2 + length / 2).map_or_else(String::new, |text| {
            char::decode_utf16(text.iter().copied()).take(200).map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
        })
    }

    struct GpuQuery {
        // PDH handles are opaque pointer-sized tokens, used only under the chat lock.
        query: usize,
        counter: usize,
        adapters: Vec<String>,
    }

    impl GpuQuery {
        fn open() -> Option<Self> {
            let adapters: Vec<_> = adapters().into_iter().map(|(luid, _)| {
                format!("luid_0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart)
            }).collect();
            if adapters.is_empty() {
                return None;
            }
            let mut query = PDH_HQUERY::default();
            if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
                return None;
            }
            let mut sampler = Self { query: query.0 as usize, counter: 0, adapters };
            let mut counter = PDH_HCOUNTER::default();
            // One wildcard counter keeps samples for new instances. Filter by exact PID and dedicated LUID below.
            if unsafe { PdhAddEnglishCounterW(query, w!(r"\GPU Engine(*)\Utilization Percentage"), 0, &mut counter) } != 0 {
                return None;
            }
            sampler.counter = counter.0 as usize;
            let _ = unsafe { PdhCollectQueryData(query) };
            Some(sampler)
        }

        fn sample(&mut self) -> Option<HashMap<u32, Option<f64>>> {
            if unsafe { PdhCollectQueryData(PDH_HQUERY(self.query as *mut c_void)) } != 0 {
                return None;
            }
            let counter = PDH_HCOUNTER(self.counter as *mut c_void);
            let (mut bytes, mut count) = (0, 0);
            let format = PDH_FMT_DOUBLE;
            match unsafe { PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, None) } {
                0 if count == 0 => return Some(HashMap::new()),
                PDH_MORE_DATA => {}
                _ => return None,
            }
            let words = (bytes as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
            let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); words];
            if unsafe { PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, Some(items.as_mut_ptr())) } != 0 {
                return None;
            }
            let mut sums = HashMap::new();
            for item in items.get(..count as usize)? {
                // On success PDH returns null-terminated instance names in the live output buffer.
                let name = unsafe { item.szName.to_string() }.ok()?;
                let Some((pid, suffix)) = name.strip_prefix("pid_").and_then(|name| name.split_once('_')) else { continue };
                if !self.adapters.iter().any(|luid| suffix.strip_prefix(luid).is_some_and(|rest| rest.starts_with('_'))) {
                    continue;
                }
                let Ok(pid) = pid.parse::<u32>() else { continue };
                let total = sums.entry(pid).or_insert(Some(0.0));
                if matches!(item.FmtValue.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
                    let value = unsafe { item.FmtValue.Anonymous.doubleValue };
                    *total = total.filter(|_| value.is_finite()).map(|total| total + value.max(0.0));
                } else {
                    *total = None;
                }
            }
            Some(sums)
        }
    }

    impl Drop for GpuQuery {
        fn drop(&mut self) {
            if self.query != 0 {
                let _ = unsafe { PdhCloseQuery(PDH_HQUERY(self.query as *mut c_void)) };
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn cores() -> u32 { std::thread::available_parallelism().map_or(1, |cores| cores.get() as u32) }
    pub fn ram_bytes() -> u64 { 0 }
    pub fn disk_free_bytes() -> u64 { 0 }
    pub fn cpu_name() -> Option<String> { None }
    pub fn physical_cores() -> u32 { 0 }
    pub fn ram_kind() -> Option<String> { None }
    pub fn gpus() -> Vec<Value> { Vec::new() }
    pub fn steam_folder() -> Option<PathBuf> { None }
    pub fn top_programs(_: usize) -> Vec<String> { Vec::new() }
    pub(crate) fn apply_limits(_: Limits) {}

    pub struct Job;

    impl Job {
        pub fn new() -> Option<Self> { None }
        pub fn attach(self, _: &dyn portable_pty::Child) -> Option<Self> { None }
        pub fn terminate(self) -> bool { false }
        pub fn processes(&mut self) -> Result<Value, String> { Err(crate::i18n::t("error.process-jobs-unavailable", &[])) }
        pub fn kill(&self, _: u32, _: Option<u64>) -> Result<Value, String> { Err(crate::i18n::t("error.process-jobs-unavailable", &[])) }
        pub fn end_idle(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_budgets() {
        assert_eq!(Config::default().effective(8, 8 * GIB),
            json!({"mode":"balanced","cpu":40,"ram":40,"gpu":30,"parallel":3,"priority":"normal"}));
        assert_eq!(Config { mode: Mode::Light, custom: None, ..Config::default() }.effective(8, 8 * GIB),
            json!({"mode":"light","cpu":10,"ram":10,"gpu":0,"parallel":1,"priority":"below_normal"}));
        let performance = Config { mode: Mode::Performance, ..Config::default() };
        assert_eq!(performance.effective(8, 8 * GIB),
            json!({"mode":"performance","cpu":87.5,"ram":75.0,"gpu":90,"parallel":0,"priority":"normal"}));
        assert!((performance.effective(16, 32 * GIB)["ram"].as_f64().unwrap() - 85.0).abs() < 1e-8);
        assert_eq!(performance.effective(4, GIB)["ram"], 0.0);
    }

    #[test]
    fn scope_moves_the_cpu_cap_to_each_chat() {
        let limits = Limits { cpu_rate: 4000, light: false, gpu_class: 1, per_chat: false };
        assert_eq!(cpu_caps(limits), (Some(4000), None));
        assert_eq!(cpu_caps(Limits { per_chat: true, ..limits }), (None, Some(4000)));
        // A message without the field keeps the shared cap.
        let old: Limits = serde_json::from_value(json!({"cpu_rate": 1, "light": true, "gpu_class": 0})).unwrap();
        assert!(!old.per_chat);
    }

    #[test]
    fn scope_loads_and_defaults_to_all() {
        let dir = std::env::temp_dir().join(format!("frugal-scope-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("performance.json");
        for (text, scope) in [("{}", Scope::All), (r#"{"scope":"chat"}"#, Scope::Chat), (r#"{"scope":"all"}"#, Scope::All), (r#"{"scope":"each"}"#, Scope::All)] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(Config::load(&file).scope, scope, "{text}");
        }
        assert_eq!(serde_json::to_value(Config { scope: Scope::Chat, ..Config::default() }).unwrap()["scope"], "chat");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gpu_percent_maps_to_scheduling_class() {
        for (gpu, class) in [(0, 0), (1, 1), (49, 1), (50, 2), (100, 2)] {
            assert_eq!(gpu_class(gpu), class, "{gpu}");
        }
    }

    #[test]
    fn cpu_rate_matches_plugin() {
        let performance = Config { mode: Mode::Performance, ..Config::default() };
        for (cores, rate) in [(0, 9000), (1, 9000), (2, 5000), (3, 6666), (8, 8750), (10, 9000), (16, 9000)] {
            assert_eq!(performance.cpu_rate(cores), rate);
        }
        assert_eq!(Config::default().cpu_rate(8), 4000);
        assert_eq!(Config { mode: Mode::Light, custom: None, ..Config::default() }.cpu_rate(8), 1000);
    }

    #[test]
    fn validates_perf_set_input() {
        let budget = Budget { cpu: 1, ram: 100, gpu: 1, parallel: 32 };
        assert_eq!(validate("custom", Some(budget), None).unwrap().budget(), budget);
        assert_eq!(validate("balanced", None, Some(budget)).unwrap().custom, Some(budget));
        assert_eq!(validate("custom", None, Some(budget)).unwrap().budget(), budget);
        assert!(validate("custom", None, None).is_err());
        assert!(validate("unknown", None, None).is_err());
        assert!(validate("custom", Some(Budget { gpu: 0, ..budget }), None).is_ok());
        for invalid in [Budget { cpu: 0, ..budget }, Budget { ram: 101, ..budget },
            Budget { gpu: -1, ..budget }, Budget { parallel: 33, ..budget }] {
            assert!(validate("light", Some(invalid), None).is_err());
        }
        for value in [json!(true), json!(1.5), json!("1"), json!(null)] {
            assert!(serde_json::from_value::<Budget>(json!({"cpu": value, "ram": 1, "gpu": 1, "parallel": 0})).is_err());
        }
    }

    #[test]
    fn reads_steam_files_and_skips_tools() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}";
        assert_eq!(vdf_values(vdf, "path"), ["D:\\SteamLibrary"]);
        assert_eq!(vdf_values("\t\"name\"\t\t\"Portal 2\"\n\t\"Name\"\t\"\"", "name"), ["Portal 2", ""]);
        assert_eq!(vdf_values(r#""name" "Game \"Title\"""#, "name"), [r#"Game "Title""#]);
        assert!(is_game("Portal 2"));
        for tool in ["Steamworks Common Redistributables", "Proton 9.0", "Steam Linux Runtime 3.0", "", "Valheim Dedicated Server"] {
            assert!(!is_game(tool), "{tool}");
        }
    }

    #[test]
    fn background_is_what_shells_started() {
        let rows = [
            (1, 0, "node.exe", true), (3, 1, "conhost.exe", false), (4, 1, "bash.exe", false), (5, 4, "node.exe", false),
            (6, 1, "cmd.exe", false), (7, 1, "node.exe", false), (8, 7, "python.exe", false), (9, 8, "bash.exe", false),
            // Delegated work: Claude started from a shell, and what it starts.
            (10, 5, "claude.exe", false), (11, 10, "node.exe", false), (12, 11, "bash.exe", false),
        ];
        let mut found: Vec<_> = background(&rows).into_iter().collect();
        found.sort_unstable();
        assert_eq!(found, [4, 5, 6]);
        let cycle = [(1, 2, "bash.exe", false), (2, 1, "node.exe", false), (3, 3, "sh.exe", false)];
        assert_eq!(background(&cycle).len(), 3);
    }

    #[test]
    fn idle_minutes_load_and_default() {
        let dir = std::env::temp_dir().join(format!("frugal-idle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("performance.json");
        for (text, minutes) in [("{}", 60), (r#"{"idle_minutes":30}"#, 30), (r#"{"idle_minutes":0}"#, 0), (r#"{"idle_minutes":45}"#, 60), (r#"{"idle_minutes":"30"}"#, 60)] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(Config::load(&file).idle_minutes, minutes, "{text}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // A raw SMBIOS table of (type, formatted length, fields at offsets) structures, each with one string.
    fn smbios(entries: &[(u8, usize, &[(usize, &[u8])])]) -> Vec<u8> {
        let mut data = Vec::new();
        for &(kind, length, fields) in entries {
            let mut entry = vec![0u8; length];
            (entry[0], entry[1]) = (kind, length as u8);
            for &(at, bytes) in fields {
                entry[at..at + bytes.len()].copy_from_slice(bytes);
            }
            data.extend(entry);
            data.extend(b"DIMM 0\0\0");
        }
        let mut table = vec![0, 3, 5, 0];
        table.extend((data.len() as u32).to_le_bytes());
        table.extend(data);
        table
    }

    #[test]
    fn smbios_memory_type_and_speed() {
        let empty: &[(usize, &[u8])] = &[(0x12, &[0x02])];
        let ddr5: &[(usize, &[u8])] = &[(0x0c, &[0, 64]), (0x12, &[0x22]), (0x15, &6400u16.to_le_bytes()), (0x20, &6000u16.to_le_bytes())];
        let table = smbios(&[(0, 24, &[]), (17, 0x5c, empty), (17, 0x5c, ddr5), (127, 4, &[])]);
        assert_eq!(memory_kind(&table).as_deref(), Some("DDR5-6000"));
        // An older, shorter structure has only the rated speed.
        let ddr4: &[(usize, &[u8])] = &[(0x0c, &[0, 32]), (0x12, &[0x1a]), (0x15, &3200u16.to_le_bytes())];
        assert_eq!(memory_kind(&smbios(&[(17, 0x1b, ddr4)])).as_deref(), Some("DDR4-3200"));
        let extended: &[(usize, &[u8])] = &[(0x0c, &[0, 32]), (0x12, &[0x22]), (0x20, &[0xff, 0xff]), (0x58, &70_000u32.to_le_bytes())];
        assert_eq!(memory_kind(&smbios(&[(17, 0x5c, extended)])).as_deref(), Some("DDR5-70000"));
        let no_speed: &[(usize, &[u8])] = &[(0x0c, &[0, 32]), (0x12, &[0x23])];
        assert_eq!(memory_kind(&smbios(&[(17, 0x1b, no_speed)])).as_deref(), Some("LPDDR5"));
        let unknown: &[(usize, &[u8])] = &[(0x0c, &[0, 32]), (0x12, &[0x02]), (0x15, &3200u16.to_le_bytes())];
        assert_eq!(memory_kind(&smbios(&[(17, 0x1b, unknown)])), None);
        assert_eq!(memory_kind(&smbios(&[(17, 0x5c, empty)])), None);
        // Truncated or malformed tables answer None instead of panicking.
        for end in 0..table.len() {
            let _ = memory_kind(&table[..end]);
        }
        assert_eq!(memory_kind(&[0, 3, 5, 0, 4, 0, 0, 0, 17, 0, 0, 0]), None);
    }

    #[test]
    fn processor_names_are_trimmed() {
        assert_eq!(cpu_label("AMD Ryzen 7 7800X3D 8-Core Processor           ").as_deref(), Some("AMD Ryzen 7 7800X3D"));
        assert_eq!(cpu_label("13th Gen Intel(R) Core(TM) i7-13700K").as_deref(), Some("13th Gen Intel Core i7-13700K"));
        assert_eq!(cpu_label("   "), None);
    }

    #[test]
    fn cpu_delta_is_percent_of_the_whole_machine() {
        let second = Duration::from_secs(1);
        assert_eq!(cpu_pct(10_000_000, 20_000_000, second, 4), 25.0);
        assert_eq!(cpu_pct(20, 5, second, 4), 0.0);
        assert_eq!(cpu_pct(0, 40_000_000, second, 4), 100.0);
        assert_eq!(cpu_pct(0, 100, Duration::ZERO, 4), 0.0);
        assert_eq!(cpu_pct(0, 100, second, 0), 0.0);
    }
}
