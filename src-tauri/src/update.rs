// Updates: a newer installer in the build folder this exe was built from, the latest GitHub release, or a picked file.
// The installer runs silently (NSIS /S keeps the install's mode and folder, /R opens the Deck again) and the Deck quits so it can be replaced.
// frugal: releases are not signed; tauri-plugin-updater with a minisign key would reject a tampered installer.

use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager, WebviewWindow};
use crate::accounts::{self, Accounts};
use tauri_plugin_dialog::DialogExt;

const RELEASES: &str = "https://api.github.com/repos/frugal-hq/deck/releases/latest";
const DOWNLOADS: &str = "https://github.com/frugal-hq/deck/releases/download/";
// The NSIS installer cargo tauri build makes; the styled setup around it has another name.
const SUFFIX: &str = "_x64-setup.exe";
const NO_WINDOW: u32 = 0x0800_0000;
const FRUGAL_REPO: &str = "frugal-hq/frugal";
// GitHub allows 60 unauthenticated requests an hour and the badge checks each minute, so its answers are reused for 10 minutes.
const REMOTE_TTL: Duration = Duration::from_secs(600);
type Remote = (Result<Option<Value>, String>, Value);
static REMOTE: Mutex<Option<(Instant, Value, Remote)>> = Mutex::new(None);
type ClaudeBinary = (PathBuf, u64, SystemTime);
const CLAUDE_VERSION_TTL: Duration = Duration::from_secs(30);
static CLAUDE_VERSION: Mutex<Option<(ClaudeBinary, Instant, String)>> = Mutex::new(None);
static CLAUDE_UPDATING: Mutex<()> = Mutex::new(());
static ACCOUNT_SWITCH: Mutex<Option<(String, bool)>> = Mutex::new(None);

fn parse_claude_version(output: &str) -> Option<&str> {
    let version = output.split_whitespace().next()?;
    let version = version.strip_prefix('v').unwrap_or(version);
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let number = |part: &str| numeric(part) && (part == "0" || !part.starts_with('0'));
    let identifiers = |parts: &str, prerelease: bool| parts.split('.').all(|part| {
        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && (!prerelease || !numeric(part) || number(part))
    });
    let (release, build) = version.split_once('+').unwrap_or((version, ""));
    let (core, pre) = release.split_once('-').unwrap_or((release, ""));
    (core.split('.').count() == 3 && core.split('.').all(number)
        && (!release.contains('-') || identifiers(pre, true))
        && (!version.contains('+') || identifiers(build, false))).then_some(version)
}

fn run_claude(path: &Path, arg: &str, timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(path);
    command.env_clear().envs(crate::chat::clean_env()).arg(arg).stdin(Stdio::null());
    if let Some(home) = std::env::var_os("USERPROFILE") {
        command.current_dir(home);
    }
    accounts::run(&mut command, timeout)
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
        .map_err(|error| error.to_string().trim().to_owned())
}

pub(crate) fn claude_version(path: &Path, refresh: bool) -> Result<String, String> {
    let mut cache = CLAUDE_VERSION.lock().unwrap();
    let binary = || {
        let metadata = path.metadata().ok()?;
        Some((path.to_owned(), metadata.len(), metadata.modified().ok()?))
    };
    let before = binary();
    if let Some((_, _, version)) = cache.as_ref().filter(|(key, checked, _)| {
        !refresh && checked.elapsed() < CLAUDE_VERSION_TTL && before.as_ref() == Some(key)
    }) {
        return Ok(version.clone());
    }
    *cache = None;
    let output = run_claude(path, "--version", Duration::from_secs(5))?;
    let version = parse_claude_version(&output)
        .ok_or_else(|| crate::i18n::t("update.claude.invalid-version", &[]))?.to_owned();
    if let Some(key) = before.filter(|key| binary().as_ref() == Some(key)) {
        *cache = Some((key, Instant::now(), version.clone()));
    }
    Ok(version)
}

// Claude Code that ties a session to the account it began on asks again on every resume under another one; older ones reject the flag.
pub(crate) fn allows_account_switch(path: &Path) -> bool {
    let Ok(version) = claude_version(path, false) else { return false };
    let mut cache = ACCOUNT_SWITCH.lock().unwrap();
    if let Some((_, allows)) = cache.as_ref().filter(|(checked, _)| *checked == version) { return *allows; }
    let allows = run_claude(path, "--help", Duration::from_secs(10)).is_ok_and(|help| help.contains("--allow-account-switch"));
    *cache = Some((version, allows));
    allows
}

#[tauri::command]
pub async fn update_claude_version() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let path = crate::chat::find_claude().ok_or_else(crate::chat::no_claude)?;
        claude_version(&path, false)
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn update_claude() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let _update = CLAUDE_UPDATING.lock().unwrap();
        let path = crate::chat::find_claude().ok_or_else(crate::chat::no_claude)?;
        let previous = claude_version(&path, false).ok();
        let output = run_claude(&path, "update", Duration::from_secs(300))?;
        let installed = crate::chat::find_claude().ok_or_else(crate::chat::no_claude)?;
        let version = claude_version(&installed, true)?;
        Ok(json!({ "output": output, "previous": previous, "version": version }))
    }).await.map_err(|error| error.to_string())?
}

// Windows ships curl.exe, so no HTTP client is compiled in.
pub(crate) fn curl() -> Command {
    let mut command = Command::new(crate::elevated::system32().join("curl.exe"));
    command.creation_flags(NO_WINDOW);
    command
}

fn newer(tag: &str, current: &str) -> bool {
    let parts = |version: &str| version.trim_start_matches('v').split('.').map(|part| part.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    parts(tag) > parts(current)
}

// Where cargo tauri build puts the installer, on the computer this exe was built on. build.rs records the folder of each build in
// the Deck's data folder, so a repo that moved since this exe was built still shows its new installers; the compiled-in folder is the fallback.
// End users never run build.rs, so they have no record and no folder, and only get GitHub releases.
fn build_folder() -> PathBuf {
    crate::recorder::deck_file("build-folder.txt")
        .and_then(|file| std::fs::read_to_string(file).ok())
        .map(|text| PathBuf::from(text.trim()))
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/bundle/nsis"))
}

// The installer copies the exe with its build time, and the bundle step follows it by seconds, so a later build is newer.
fn local_build() -> Option<Value> {
    let folder = build_folder();
    let exe = std::env::current_exe().ok()?.metadata().ok()?.modified().ok()?;
    let (path, built) = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(SUFFIX))
        .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?.modified().ok()?)))
        .max_by_key(|(_, built)| *built)?;
    let newer = built > exe + Duration::from_secs(60);
    let built = built.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    newer.then(|| json!({ "path": path, "built": built }))
}

fn latest_release() -> Result<Option<Value>, String> {
    let output = curl().args(["-fsSL", "--max-time", "15", "-A", "frugal-deck", "-H", "Accept: application/vnd.github+json", RELEASES]).output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let release: Value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    if !newer(tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let url = release["assets"].as_array().into_iter().flatten().filter_map(|asset| asset["browser_download_url"].as_str()).find(|url| url.starts_with(DOWNLOADS) && url.ends_with(SUFFIX));
    Ok(Some(json!({ "version": tag.trim_start_matches('v'), "url": url, "page": release["html_url"] })))
}

// Chats allow frugal's server by the command of the copy they load, which moves with each install; listed before returning,
// so a chat restarted right after an update gets the new command.
fn relearn(app: &AppHandle) {
    crate::mcp::list(&app.state::<Mutex<Accounts>>(), &json!({ "global": true }));
}

// Where the Deck installs frugal from, as Claude Code records it: { source: "github", repo } or { source: "directory", path }.
fn frugal_source(config_dir: &Path) -> Value {
    std::fs::read(config_dir.join("plugins/known_marketplaces.json")).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()).map_or(Value::Null, |known| known["frugal"]["source"].clone())
}

// A folder with uncommitted changes would install work in progress to every chat. No git, or not a repository: allowed.
fn dirty(path: &str) -> Option<String> {
    let output = Command::new("git").args(["-C", path, "status", "--porcelain"]).creation_flags(NO_WINDOW).stdin(Stdio::null()).output().ok()?;
    (output.status.success() && !output.stdout.is_empty()).then(|| crate::i18n::t("error.folder-has-uncommitted-changes", &[("path", &path)]))
}

// The newest frugal its source offers (the folder's plugin.json, or the repository's on GitHub), whether it is newer than the
// installed one, and whether the folder has uncommitted changes, which an update would refuse.
fn frugal_latest(source: &Value, installed: &str) -> Value {
    let manifest = match source["source"].as_str() {
        Some("directory") => source["path"].as_str().and_then(|path| std::fs::read(Path::new(path).join(".claude-plugin/plugin.json")).ok()),
        Some("github") => source["repo"].as_str().filter(|repo| repo.split('/').count() == 2 && repo.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))).and_then(|repo| {
            // The API, not raw.githubusercontent.com: raw files stay cached for 5 minutes after a push.
            let url = format!("https://api.github.com/repos/{repo}/contents/.claude-plugin/plugin.json");
            let output = curl().args(["-fsSL", "--max-time", "15", "-A", "frugal-deck", "-H", "Accept: application/vnd.github.raw", &url]).output().ok()?;
            output.status.success().then_some(output.stdout)
        }),
        _ => None,
    };
    // plugin.json may start with a byte order mark, which serde_json rejects.
    let version = manifest.and_then(|bytes| serde_json::from_str::<Value>(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}')).ok()).map_or(Value::Null, |manifest| manifest["version"].clone());
    let changed = source["source"] == "directory" && source["path"].as_str().and_then(dirty).is_some();
    json!({ "version": version, "newer": version.as_str().is_some_and(|version| newer(version, installed)), "dirty": changed })
}

// `claude plugin` commands in the Deck store.
fn claude_plugin(app: &AppHandle) -> Result<(PathBuf, impl Fn(&[&str]) -> Result<Vec<u8>, String>), String> {
    let claude = crate::chat::find_claude().ok_or_else(|| crate::i18n::t("error.no-claude", &[]))?;
    let accounts = app.state::<Mutex<Accounts>>();
    let accounts = accounts.lock().unwrap();
    let store = accounts.store_dir();
    let env = crate::chat::claude_env(&accounts, Some(&store));
    let home = accounts.home.clone();
    Ok((store, move |args: &[&str]| {
        let mut command = Command::new(&claude);
        command.env_clear().envs(&env).args(args).current_dir(&home).stdin(Stdio::null());
        accounts::run(&mut command, Duration::from_secs(300)).map_err(|error| error.to_string().trim().to_owned())
    }))
}

#[tauri::command]
pub async fn update_check(app: AppHandle, force: Option<bool>) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        let store = app.state::<Mutex<Accounts>>().lock().unwrap().store_dir();
        let frugal = accounts::frugal_install(&store)["version"].clone();
        let source = frugal_source(&store);
        let check = || frugal.as_str().map_or(Value::Null, |installed| frugal_latest(&source, installed));
        // A folder source is read locally each time, so its uncommitted changes show at once; a new frugal or source refetches.
        let github = source["source"] == "github";
        let key = json!([source, frugal]);
        let mut age = Duration::ZERO;
        let (remote, cached) = {
            let mut cache = REMOTE.lock().unwrap();
            match cache.as_ref().filter(|(at, k, _)| force != Some(true) && at.elapsed() < REMOTE_TTL && *k == key) {
                Some((at, _, remote)) => {
                    age = at.elapsed();
                    remote.clone()
                }
                None => {
                    let remote = (latest_release(), if github { check() } else { Value::Null });
                    *cache = Some((Instant::now(), key, remote.clone()));
                    remote
                }
            }
        };
        let latest = if github { cached } else { check() };
        // A folder source was just read.
        let checked_age = if github { age.as_millis() as u64 } else { 0 };
        let folder = Some(build_folder()).filter(|folder| folder.is_dir());
        json!({ "version": env!("CARGO_PKG_VERSION"), "local": local_build(), "remote": remote.as_ref().ok().cloned().flatten(), "error": remote.err(), "buildFolder": folder,
                "frugal": frugal, "frugalSource": source, "frugalLatest": latest, "checkedAge": checked_age,
                "folder": std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)), "frugalFolder": accounts::frugal_dir(&store) })
    })
    .await
    .unwrap_or_default()
}

// Chats on every account load the Deck store's frugal with --plugin-dir.
// Returns Claude Code's own last line, such as `Plugin "frugal" updated from 0.27.7 to 0.28.0`.
#[tauri::command]
pub async fn update_frugal(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (store, step) = claude_plugin(&app)?;
        let source = frugal_source(&store);
        if let Some(error) = source["path"].as_str().filter(|_| source["source"] == "directory").and_then(dirty) {
            return Err(error);
        }
        crate::activity::check_plugins(&store);
        let output = step(&["plugin", "marketplace", "update", "frugal"])
            .and_then(|_| step(&["plugin", "update", "frugal@frugal"]));
        crate::activity::check_plugins(&store);
        let output = output?;
        let output = String::from_utf8_lossy(&output);
        let last = output.lines().map(|line| line.trim_start_matches(|c: char| !c.is_alphanumeric())).filter(|line| !line.is_empty()).last().unwrap_or_default();
        Ok(last.split(" Restart").next().unwrap_or_default().trim_end_matches('.').to_owned())
    })
    .await
    .map_err(|error| error.to_string())?
}

// Uninstalls and installs frugal again from its source. The marketplace is refreshed first, so a source that cannot be
// read leaves the installed copy in place.
#[tauri::command]
pub async fn update_frugal_reinstall(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (store, step) = claude_plugin(&app)?;
        let source = frugal_source(&store);
        if let Some(error) = source["path"].as_str().filter(|_| source["source"] == "directory").and_then(dirty) {
            return Err(error);
        }
        crate::activity::check_plugins(&store);
        let output = step(&["plugin", "marketplace", "update", "frugal"])
            .and_then(|_| step(&["plugin", "uninstall", "frugal@frugal"]))
            .and_then(|_| step(&["plugin", "install", "frugal@frugal"]));
        crate::activity::check_plugins(&store);
        output?;
        relearn(&app);
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

// Switches the Deck store between frugal on GitHub and a folder that holds its marketplace, such as a clone of the repo; returns the new source, or "" when no folder was picked.
// Removing the marketplace uninstalls frugal and wipes its plugin data (per-session markers only), so it is added and installed again; a failed add puts the old source back.
#[tauri::command]
pub async fn update_frugal_source(app: AppHandle, window: WebviewWindow, github: bool) -> Result<String, String> {
    let folder = if github {
        None
    } else {
        let picked = tauri::async_runtime::spawn_blocking(move || window.dialog().file().set_parent(&window).blocking_pick_folder()).await.map_err(|error| error.to_string())?;
        match picked.and_then(|folder| folder.into_path().ok()) {
            Some(folder) => Some(folder),
            None => return Ok(String::new()),
        }
    };
    tauri::async_runtime::spawn_blocking(move || {
        let target = match &folder {
            Some(folder) => {
                let manifest: Value = std::fs::read(folder.join(".claude-plugin/marketplace.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
                if manifest["name"] != "frugal" {
                    return Err(crate::i18n::t("error.frugal-marketplace-missing", &[]));
                }
                let path = folder.to_string_lossy().into_owned();
                if let Some(error) = dirty(&path) {
                    return Err(error);
                }
                path
            }
            None => FRUGAL_REPO.to_owned(),
        };
        let (store, step) = claude_plugin(&app)?;
        let old = frugal_source(&store);
        if !old.is_null() { step(&["plugin", "marketplace", "remove", "frugal"])?; }
        let old = ["repo", "path", "url"].iter().find_map(|key| old[*key].as_str()).map(str::to_owned);
        if let Err(error) = step(&["plugin", "marketplace", "add", &target]) {
            if let Some(old) = old {
                if step(&["plugin", "marketplace", "add", &old]).is_ok() {
                    let _ = step(&["plugin", "install", "frugal@frugal"]);
                }
            }
            return Err(error);
        }
        step(&["plugin", "install", "frugal@frugal"])?;
        relearn(&app);
        Ok(target)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn update_pick(window: WebviewWindow) -> Option<PathBuf> {
    let file = tauri::async_runtime::spawn_blocking(move || window.dialog().file().set_parent(&window).add_filter("Installer", &["exe"]).blocking_pick_file()).await;
    file.ok()??.into_path().ok()
}

// A release download, or an installer file on this computer.
fn installer(source: &str) -> Result<PathBuf, String> {
    if let Some(name) = source.strip_prefix(DOWNLOADS).and_then(|rest| rest.rsplit('/').next()).filter(|name| name.ends_with(SUFFIX) && !name.contains(['\\', '/', '?'])) {
        let folder = std::env::temp_dir().join("frugal-deck-update");
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        let file = folder.join(name);
        let output = curl().args(["-fsSL", "--max-time", "600", "-A", "frugal-deck", "-o"]).arg(&file).arg(source).output().map_err(|error| error.to_string())?;
        return if output.status.success() { Ok(file) } else { Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()) };
    }
    let file = PathBuf::from(source);
    if file.is_absolute() && file.is_file() && file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        Ok(file)
    } else {
        Err(crate::i18n::t("error.not-an-installer", &[]))
    }
}

#[tauri::command]
pub async fn update_install(app: AppHandle, source: String) -> Result<(), String> {
    let file = tauri::async_runtime::spawn_blocking(move || installer(&source)).await.map_err(|error| error.to_string())??;
    // Returns once Windows has started it, after its administrator prompt, so a refused prompt keeps the Deck open.
    tauri::async_runtime::spawn_blocking(move || launch(&file)).await.map_err(|error| error.to_string())?.map_err(|error| error.message())?;
    app.exit(0);
    Ok(())
}

// The installer asks for administrator rights in its manifest, which CreateProcess refuses and ShellExecute prompts for.
// It starts outside the Deck's folder, so nothing holds the folder while the exe is replaced.
fn launch(file: &Path) -> windows_core::Result<()> {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
    use windows_core::{HSTRING, PCWSTR};
    let (file, args, folder) = (HSTRING::from(file), HSTRING::from("/S /R"), HSTRING::from(std::env::temp_dir().as_path()));
    let mut info = SHELLEXECUTEINFOW { cbSize: size_of::<SHELLEXECUTEINFOW>() as u32, lpFile: PCWSTR(file.as_ptr()), lpParameters: PCWSTR(args.as_ptr()), lpDirectory: PCWSTR(folder.as_ptr()), ..Default::default() };
    unsafe { ShellExecuteExW(&mut info) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("v0.2.0", "0.1.0"));
        assert!(newer("0.10.0", "0.9.9"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("", "0.1.0"));
    }

    #[test]
    fn parses_claude_versions() {
        assert_eq!(parse_claude_version("2.1.337 (Claude Code)"), Some("2.1.337"));
        assert_eq!(parse_claude_version("  v2.10.0-rc.2+build.01"), Some("2.10.0-rc.2+build.01"));
        for invalid in ["", "Claude Code", "2.1", "02.1.0", "2.1.0-01", "2.1.0+", "2.1.0-rc..1", "2.1.0+build+2"] {
            assert_eq!(parse_claude_version(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn takes_only_release_installers() {
        assert!(installer("https://example.com/Frugal Deck_0.2.0_x64-setup.exe").is_err());
        assert!(installer("relative.exe").is_err());
        assert!(installer(&format!("{DOWNLOADS}v0.2.0/notes.txt")).is_err());
    }
}
