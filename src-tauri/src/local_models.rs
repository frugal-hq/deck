// Settings > Providers > Local models: Ollama, LM Studio and llama.cpp on this PC, and machines on the network the person added. Deck finds
// them, lists their models and offers those models to the Deck AI features (ai_models.rs); `ask` is the call a feature makes.
// Machines live in ~/.frugal-deck/settings.json as {"localModels": {"machines": [{"addr", "kind", "added"}], "off": [id, ...]}}.
// No HTTP client is compiled in (see update.rs): curl.exe does the requests: never through a proxy for servers on this PC and the network, through the person's proxy settings for huggingface.co.

use crate::accounts::{object, Accounts};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

const OLLAMA_PORT: u16 = 11434;
const LMSTUDIO_PORT: u16 = 1234;
const LLAMACPP_PORT: u16 = 8080;
// CVE-2026-7482 ("Bleeding Llama"): before this Ollama version, anyone who reaches the port can read the process memory.
const CVE_FIXED: (u64, u64, u64) = (0, 17, 1);
const CVE_ID: &str = "CVE-2026-7482";
const KINDS: [Kind; 3] = [Kind::Ollama, Kind::LmStudio, Kind::LlamaCpp];
const PC_HOST: &str = "127.0.0.1";
// (connect, total) seconds: this PC answers at once or not at all; a machine on the network gets a little longer.
const PC_WAIT: (u64, u64) = (1, 3);
const NET_WAIT: (u64, u64) = (3, 6);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Ollama,
    LmStudio,
    LlamaCpp,
}

impl Kind {
    fn key(self) -> &'static str { match self { Kind::Ollama => "ollama", Kind::LmStudio => "lmstudio", Kind::LlamaCpp => "llamacpp" } }
    fn from_key(key: &str) -> Option<Kind> { KINDS.into_iter().find(|kind| kind.key() == key) }
    fn port(self) -> u16 { match self { Kind::Ollama => OLLAMA_PORT, Kind::LmStudio => LMSTUDIO_PORT, Kind::LlamaCpp => LLAMACPP_PORT } }
}

// Why a request failed, as a code the renderer turns into text.
#[derive(Debug, PartialEq)]
pub struct Fail {
    pub code: &'static str,
    pub detail: String,
}

fn fail(code: &'static str, detail: impl Into<String>) -> Fail { Fail { code, detail: detail.into() } }

// A host name or address with an optional port: `host`, `host:port`, `[v6]` or `[v6]:port`. Returns the host as written in a URL
// (lowercase, IPv6 in brackets) and the port. No scheme, path, credentials, spaces or other characters.
pub fn parse_host(input: &str) -> Result<(String, Option<u16>), Fail> {
    let bad = || fail("invalid", input);
    let text = input.trim();
    if text.is_empty() || text.len() > 260 { return Err(bad()); }
    let (host, port) = if let Some(rest) = text.strip_prefix('[') {
        let (inner, after) = rest.split_once(']').ok_or_else(bad)?;
        inner.parse::<Ipv6Addr>().map_err(|_| bad())?;
        (format!("[{}]", inner.to_ascii_lowercase()), if after.is_empty() { None } else { Some(after.strip_prefix(':').ok_or_else(bad)?.to_owned()) })
    } else {
        let mut parts = text.split(':');
        let (host, port, extra) = (parts.next().unwrap_or(""), parts.next(), parts.next());
        if extra.is_some() { return Err(bad()); }
        let numeric = host.chars().all(|c| c.is_ascii_digit() || c == '.');
        if numeric && host.parse::<Ipv4Addr>().is_err() { return Err(bad()); }
        let name = host.len() <= 253 && !host.is_empty() && host.split('.').all(|label| {
            (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-') && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
        if !name { return Err(bad()); }
        (host.to_ascii_lowercase(), port.map(str::to_owned))
    };
    let Some(port) = port else { return Ok((host, None)) };
    if !port.bytes().all(|b| b.is_ascii_digit()) || port.len() > 5 { return Err(bad()); }
    match port.parse::<u16>() {
        Ok(port) if port > 0 => Ok((host, Some(port))),
        _ => Err(bad()),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    pub size: Option<u64>,
    pub quant: Option<String>,
    pub params: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Info {
    pub version: Option<String>,
    pub models: Vec<ModelInfo>,
}

fn text(value: &Value) -> Option<String> { value.as_str().filter(|text| !text.is_empty()).map(str::to_owned) }

// Embedding models cannot chat.
fn chats(name: &str) -> bool { !name.to_ascii_lowercase().contains("embed") }

pub fn parse_ollama_version(body: &str) -> Option<String> { text(&serde_json::from_str::<Value>(body).ok()?["version"]) }

// GET /props on llama-server: {"build_info": "b6420-1a2b3c4"}
// Whether a GET /props body is llama.cpp's: LM Studio also answers /v1/models, so this is what tells the two apart.
pub fn is_llamacpp_props(body: &str) -> bool {
    serde_json::from_str::<Value>(body).is_ok_and(|props| props.get("build_info").is_some() || props.get("default_generation_settings").is_some())
}

pub fn parse_llamacpp_version(body: &str) -> Option<String> { text(&serde_json::from_str::<Value>(body).ok()?["build_info"]) }

// Whether an Ollama version is before the fix for CVE-2026-7482. A suffix ("0.16.2-rc1") is ignored; a version that does not parse
// is not flagged.
pub fn has_cve(version: &str) -> bool {
    let number = version.trim().trim_start_matches('v').split(['-', '+']).next().unwrap_or("");
    let parts: Option<Vec<u64>> = number.split('.').map(|part| part.parse().ok()).collect();
    let Some(parts) = parts.filter(|parts| (1..=3).contains(&parts.len())) else { return false };
    let found = (parts[0], parts.get(1).copied().unwrap_or(0), parts.get(2).copied().unwrap_or(0));
    found < CVE_FIXED
}

// GET /api/tags: {"models": [{"name", "size", "details": {"parameter_size", "quantization_level"}}]}
pub fn parse_ollama_models(body: &str) -> Option<Vec<ModelInfo>> {
    let reply: Value = serde_json::from_str(body).ok()?;
    Some(reply["models"].as_array()?.iter().filter_map(|model| {
        let name = text(&model["name"]).or_else(|| text(&model["model"]))?;
        chats(&name).then(|| ModelInfo { name, size: model["size"].as_u64(), quant: text(&model["details"]["quantization_level"]), params: text(&model["details"]["parameter_size"]) })
    }).collect())
}

// GET /v1/models, the OpenAI shape LM Studio answers: {"data": [{"id", "object": "model"}]}. It gives no size or quantization.
pub fn parse_openai_models(body: &str) -> Option<Vec<ModelInfo>> {
    let reply: Value = serde_json::from_str(body).ok()?;
    Some(reply["data"].as_array()?.iter().filter_map(|model| {
        let name = text(&model["id"])?;
        chats(&name).then(|| ModelInfo { name, size: None, quant: None, params: None })
    }).collect())
}

// POST /api/chat with stream false: {"message": {"content"}}
pub fn parse_ollama_chat(body: &str) -> Option<String> { text(&serde_json::from_str::<Value>(body).ok()?["message"]["content"]) }

// POST /v1/chat/completions: {"choices": [{"message": {"content"}}]}
pub fn parse_openai_chat(body: &str) -> Option<String> { text(&serde_json::from_str::<Value>(body).ok()?["choices"][0]["message"]["content"]) }

// The server's own message for a failed request, from {"error": "..."} or {"error": {"message": "..."}}.
fn server_error(body: &str) -> Option<String> {
    let reply: Value = serde_json::from_str(body).ok()?;
    text(&reply["error"]).or_else(|| text(&reply["error"]["message"]))
}

// The model's reply as JSON: the whole text, or the outermost braces when it wrapped them in prose or a code fence.
pub fn reply_json(content: &str) -> Option<Value> {
    let trimmed = content.trim();
    serde_json::from_str(trimmed).ok().or_else(|| {
        let (start, end) = (trimmed.find('{')?, trimmed.rfind('}')?);
        serde_json::from_str(trimmed.get(start..=end)?).ok()
    })
}

// One request through curl. A non-2xx answer is an error carrying the server's message.
fn http(url: &str, body: Option<&Value>, wait: (u64, u64), stopped: Option<&AtomicBool>) -> Result<String, Fail> { request(url, body, wait, stopped, true) }

// `direct` skips any proxy: servers on this PC and the network. The internet (Hugging Face) goes through the person's proxy settings.
fn request(url: &str, body: Option<&Value>, wait: (u64, u64), stopped: Option<&AtomicBool>, direct: bool) -> Result<String, Fail> {
    let mut command = crate::update::curl();
    if direct { command.args(["--noproxy", "*"]); }
    command.args(["-sS", "--connect-timeout", &wait.0.to_string(), "--max-time", &wait.1.to_string(), "-A", "frugal-deck", "-w", "\n%{http_code}"]);
    if body.is_some() { command.args(["-X", "POST", "-H", "Content-Type: application/json", "--data-binary", "@-"]); }
    let mut child = command.arg(url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|error| fail("failed", error.to_string()))?;
    let mut stdin = child.stdin.take();
    if let (Some(body), Some(stdin)) = (body, stdin.as_mut()) { let _ = stdin.write_all(body.to_string().as_bytes()); }
    drop(stdin);
    let read = |pipe: Option<Box<dyn std::io::Read + Send>>| pipe.map(|mut pipe| std::thread::spawn(move || { let mut bytes = Vec::new(); let _ = pipe.read_to_end(&mut bytes); bytes }));
    let (out, err) = (read(child.stdout.take().map(|pipe| Box::new(pipe) as _)), read(child.stderr.take().map(|pipe| Box::new(pipe) as _)));
    // A stop request kills curl, which ends the readers; curl's own --max-time ends the rest.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if stopped.is_some_and(|stopped| stopped.load(Ordering::Relaxed)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail("stopped", ""));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => return Err(fail("failed", error.to_string())),
        }
    };
    let join = |handle: Option<std::thread::JoinHandle<Vec<u8>>>| handle.and_then(|handle| handle.join().ok()).unwrap_or_default();
    let output = std::process::Output { status, stdout: join(out), stderr: join(err) };
    let out = String::from_utf8_lossy(&output.stdout);
    let Some((reply, status)) = out.rsplit_once('\n').filter(|_| output.status.success()) else {
        let code = match output.status.code() { Some(28) => "timeout", Some(7) => "refused", Some(6) => "dns", _ => "failed" };
        return Err(fail(code, String::from_utf8_lossy(&output.stderr).trim()));
    };
    match status.trim().parse::<u16>() {
        Ok(200..=299) => Ok(reply.to_owned()),
        Ok(status) => Err(fail("http", server_error(reply).unwrap_or_else(|| format!("HTTP {status}")))),
        Err(_) => Err(fail("failed", "no status")),
    }
}

// What answers at host:port as `kind`: its version and models.
fn probe(kind: Kind, host: &str, port: u16, wait: (u64, u64)) -> Result<Info, Fail> {
    let base = format!("http://{host}:{port}");
    let not_it = || fail("none", format!("{base} is not {}", kind.key()));
    match kind {
        Kind::Ollama => {
            let version = parse_ollama_version(&http(&format!("{base}/api/version"), None, wait, None)?).ok_or_else(not_it)?;
            let models = parse_ollama_models(&http(&format!("{base}/api/tags"), None, wait, None)?).ok_or_else(not_it)?;
            Ok(Info { version: Some(version), models })
        }
        Kind::LmStudio => Ok(Info { version: None, models: parse_openai_models(&http(&format!("{base}/v1/models"), None, wait, None)?).ok_or_else(not_it)? }),
        Kind::LlamaCpp => {
            let models = parse_openai_models(&http(&format!("{base}/v1/models"), None, wait, None)?).ok_or_else(not_it)?;
            let version = http(&format!("{base}/props"), None, wait, None).ok().and_then(|body| parse_llamacpp_version(&body));
            Ok(Info { version, models })
        }
    }
}

// Which server answers at `host`: on the given port, or on each server's default port. The first to answer wins; with none, the most
// telling failure (a server that answered with something else beats a silent one).
fn detect(host: &str, port: Option<u16>, hint: Option<Kind>, wait: (u64, u64)) -> Result<(Kind, u16, Info), Fail> {
    let kinds = hint.map_or(vec![Kind::LlamaCpp, Kind::LmStudio, Kind::Ollama], |kind| vec![kind]);
    let mut failures = Vec::new();
    for kind in kinds {
        let port = port.unwrap_or(kind.port());
        // Without a hint, llama.cpp must show its own signature, or an LM Studio server would be taken for it.
        if hint.is_none() && kind == Kind::LlamaCpp {
            match http(&format!("http://{host}:{port}/props"), None, wait, None) {
                Ok(body) if is_llamacpp_props(&body) => {}
                Ok(_) => { failures.push(fail("none", format!("http://{host}:{port} is not llamacpp"))); continue; }
                Err(error) => { failures.push(error); continue; }
            }
        }
        match probe(kind, host, port, wait) {
            Ok(info) => return Ok((kind, port, info)),
            // A server that showed llama.cpp's signature is not tried as LM Studio.
            Err(error) if hint.is_none() && kind == Kind::LlamaCpp => return Err(error),
            Err(error) => failures.push(error),
        }
    }
    let position = failures.iter().position(|error| error.code == "none" || error.code == "http").unwrap_or(0);
    Err(failures.swap_remove(position))
}

pub fn address(host: &str, port: u16) -> String { format!("{host}:{port}") }

pub fn server_id(kind: Kind, addr: &str) -> String { format!("{}@{addr}", kind.key()) }

pub fn model_ref(kind: Kind, addr: &str, name: &str) -> String { format!("{}@{addr}/{name}", kind.key()) }

// A model a feature can run on, as stored in aiModels: "ollama@192.168.1.40:11434/qwen3:8b".
#[derive(Clone, Debug, PartialEq)]
pub struct LocalRef {
    pub kind: Kind,
    pub addr: String,
    pub model: String,
}

pub fn parse_ref(value: &str) -> Option<LocalRef> {
    let (kind, rest) = value.split_once('@')?;
    let (addr, model) = rest.split_once('/')?;
    let kind = Kind::from_key(kind)?;
    let (host, port) = parse_host(addr).ok()?;
    let port = port?;
    (!model.trim().is_empty() && model.len() <= 200 && !model.contains(char::is_control)).then(|| LocalRef { kind, addr: address(&host, port), model: model.to_owned() })
}

fn machines(settings: &Value) -> Vec<(Kind, String, u64)> {
    settings["localModels"]["machines"].as_array().into_iter().flatten().filter_map(|machine| {
        let (host, port) = parse_host(machine["addr"].as_str()?).ok()?;
        Some((Kind::from_key(machine["kind"].as_str()?)?, address(&host, port?), machine["added"].as_u64().unwrap_or(0)))
    }).collect()
}

fn is_off(settings: &Value, id: &str) -> bool { settings["localModels"]["off"].as_array().is_some_and(|off| off.iter().any(|entry| entry == id)) }

// This PC's servers, or a machine the person added.
fn known(settings: &Value, kind: Kind, addr: &str) -> bool {
    addr == address(PC_HOST, kind.port()) || machines(settings).iter().any(|(machine, machine_addr, _)| *machine == kind && machine_addr == addr)
}

// Whether a stored choice can still run: the server is known and on, and the model is on. `listed` is what the server answered, or
// None when it did not answer (the call then fails and the fallback applies, rather than the choice being dropped for a server that is
// only off for a moment).
pub fn offered(settings: &Value, choice: &LocalRef, listed: Option<&[ModelInfo]>) -> bool {
    known(settings, choice.kind, &choice.addr)
        && !is_off(settings, &server_id(choice.kind, &choice.addr))
        && !is_off(settings, &model_ref(choice.kind, &choice.addr, &choice.model))
        && listed.is_none_or(|models| models.iter().any(|model| model.name == choice.model))
}

// Used by pick: probes only the server the choice names.
pub fn still_offered(settings: &Value, choice: &LocalRef) -> bool {
    let Ok((host, Some(port))) = parse_host(&choice.addr) else { return false };
    let wait = if choice.addr.starts_with(PC_HOST) { PC_WAIT } else { NET_WAIT };
    let listed = probe(choice.kind, &host, port, wait).ok().map(|info| info.models);
    offered(settings, choice, listed.as_deref())
}

// What the feature sends a local model: the same system prompt and input it sends Claude, with the schema as the format. Returns the
// reply parsed as JSON, like ask_claude's structured output.
pub fn ask(choice: &LocalRef, schema: &Value, system: &str, input: &str, stopped: &AtomicBool, timeout_ms: u64) -> Result<Value, String> {
    let (host, port) = parse_host(&choice.addr).ok().and_then(|(host, port)| Some((host, port?))).ok_or_else(|| "invalid address".to_owned())?;
    let messages = json!([{"role": "system", "content": system}, {"role": "user", "content": input}]);
    let (url, body) = match choice.kind {
        Kind::Ollama => (format!("http://{host}:{port}/api/chat"), json!({"model": choice.model, "stream": false, "format": schema, "messages": messages})),
        Kind::LmStudio | Kind::LlamaCpp => (format!("http://{host}:{port}/v1/chat/completions"), json!({"model": choice.model, "stream": false, "messages": messages,
            "response_format": {"type": "json_schema", "json_schema": {"name": "reply", "strict": true, "schema": schema}}})),
    };
    let wait = (NET_WAIT.0, (timeout_ms / 1000).max(1));
    let reason = |error: Fail| crate::i18n::t("error.local-model-failed", &[("model", &choice.model), ("reason", &if error.detail.is_empty() { error.code.to_owned() } else { error.detail })]);
    let reply = http(&url, Some(&body), wait, Some(stopped)).map_err(reason)?;
    let content = match choice.kind { Kind::Ollama => parse_ollama_chat(&reply), Kind::LmStudio | Kind::LlamaCpp => parse_openai_chat(&reply) };
    content.as_deref().and_then(reply_json).filter(Value::is_object)
        .ok_or_else(|| reason(fail("none", "it did not reply with the requested JSON")))
}

// Whether OLLAMA_HOST makes Ollama listen beyond this PC: 0.0.0.0, ::, or any address or name other than loopback. Unset or empty
// is Ollama's own default, 127.0.0.1.
pub fn exposes(value: &str) -> bool {
    let value = value.trim();
    let value = value.split_once("://").map_or(value, |(_, rest)| rest);
    // Without brackets, more than one colon is an IPv6 address and no port.
    let host = if let Some(rest) = value.strip_prefix('[') { rest.split(']').next().unwrap_or("") } else if value.matches(':').count() > 1 { value } else { value.split(':').next().unwrap_or("") };
    let host = host.trim_end_matches('/').to_ascii_lowercase();
    !(host.is_empty() || host == "localhost" || host == "::1" || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()))
}

// The user environment's OLLAMA_HOST (the registry value, which a running Deck's own environment may predate), else this process's.
fn ollama_host() -> Option<String> {
    let mut command = std::process::Command::new(crate::elevated::system32().join("reg.exe"));
    command.args(["query", "HKCU\\Environment", "/v", "OLLAMA_HOST"]);
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let registry = command.output().ok().filter(|output| output.status.success()).and_then(|output| {
        let out = String::from_utf8_lossy(&output.stdout).into_owned();
        let line = out.lines().find(|line| line.trim_start().starts_with("OLLAMA_HOST"))?;
        Some(line.split_whitespace().skip(2).collect::<Vec<_>>().join(" "))
    });
    registry.or_else(|| std::env::var("OLLAMA_HOST").ok()).filter(|value| !value.trim().is_empty())
}

fn server_json(kind: Kind, addr: &str, local: bool, settings: &Value, result: Result<(Info, u128), Fail>) -> Value {
    let id = server_id(kind, addr);
    let mut server = json!({"id": id, "kind": kind.key(), "addr": addr, "local": local, "off": is_off(settings, &id)});
    match result {
        Ok((info, ms)) => {
            server["running"] = json!(true);
            server["version"] = json!(info.version);
            if kind == Kind::Ollama && info.version.as_deref().is_some_and(has_cve) { server["cve"] = json!(CVE_ID); }
            server["ms"] = json!(ms);
            server["models"] = json!(info.models.iter().map(|model| {
                let reference = model_ref(kind, addr, &model.name);
                json!({"ref": reference, "name": model.name, "size": model.size, "quant": model.quant, "params": model.params, "off": is_off(settings, &reference)})
            }).collect::<Vec<_>>());
        }
        Err(error) => {
            server["running"] = json!(false);
            server["error"] = json!(error.code);
            server["detail"] = json!(error.detail);
            server["models"] = json!([]);
        }
    }
    server
}

fn timed(kind: Kind, host: &str, port: u16, wait: (u64, u64)) -> Result<(Info, u128), Fail> {
    let started = Instant::now();
    probe(kind, host, port, wait).map(|info| (info, started.elapsed().as_millis()))
}

// The models the features can offer after a scan, to tell a stored choice whose model is gone.
static LAST: Mutex<Option<Vec<String>>> = Mutex::new(None);

pub fn last_scan() -> Option<Vec<String>> { LAST.lock().unwrap().clone() }

fn scan(settings: &Value) -> Value {
    let found = machines(settings);
    let (pc, net) = std::thread::scope(|scope| {
        let pc: Vec<_> = KINDS.map(|kind| scope.spawn(move || timed(kind, PC_HOST, kind.port(), PC_WAIT))).into_iter().collect();
        let net: Vec<_> = found.iter().map(|(kind, addr, _)| {
            let (host, port) = parse_host(addr).ok().and_then(|(host, port)| Some((host, port?))).unwrap_or_default();
            scope.spawn(move || timed(*kind, &host, port, NET_WAIT))
        }).collect();
        (pc.into_iter().map(|handle| handle.join().unwrap_or_else(|_| Err(fail("failed", "")))).collect::<Vec<_>>(),
         net.into_iter().map(|handle| handle.join().unwrap_or_else(|_| Err(fail("failed", "")))).collect::<Vec<_>>())
    });
    let mut offered_refs = Vec::new();
    let mut servers = Vec::new();
    for (kind, result) in KINDS.into_iter().zip(pc) {
        servers.push(server_json(kind, &address(PC_HOST, kind.port()), true, settings, result));
    }
    let pc_count = servers.len();
    for ((kind, addr, added), result) in found.iter().zip(net) {
        let mut server = server_json(*kind, addr, false, settings, result);
        server["added"] = json!(added);
        servers.push(server);
    }
    for server in &servers {
        if server["off"] == true { continue; }
        offered_refs.extend(server["models"].as_array().into_iter().flatten().filter(|model| model["off"] == false).filter_map(|model| model["ref"].as_str().map(str::to_owned)));
    }
    *LAST.lock().unwrap() = Some(offered_refs);
    let machines = servers.split_off(pc_count);
    let host = ollama_host().filter(|value| exposes(value));
    json!({"pc": servers, "machines": machines, "exposed": host})
}

fn settings_of(app: &AppHandle) -> Value { app.state::<Mutex<Accounts>>().lock().unwrap().load() }

fn change(app: &AppHandle, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Result<(), String> {
    let state = app.state::<Mutex<Accounts>>();
    let accounts = state.lock().unwrap();
    let mut settings = accounts.load();
    let local = object(&mut settings).entry("localModels").or_insert_with(|| json!({}));
    edit(object(local));
    accounts.save(&settings).map_err(|error| error.to_string())
}

fn problem(error: Fail) -> Value { json!({"error": error.code, "detail": error.detail}) }

// Finds the servers on this PC and on the saved machines, with their models.
#[tauri::command]
pub async fn local_scan(app: AppHandle) -> Value {
    tauri::async_runtime::spawn_blocking(move || scan(&settings_of(&app))).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

// Checks an address without saving it: {"server": {...}} or {"error": code}.
#[tauri::command]
pub async fn local_machine_verify(host: String, kind: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || check(&host, &kind).map_or_else(problem, |server| json!({"server": server}))).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

fn check(host: &str, kind: &str) -> Result<Value, Fail> {
    let (name, port) = parse_host(host)?;
    let hint = if kind == "auto" { None } else { Some(Kind::from_key(kind).ok_or_else(|| fail("invalid", kind))?) };
    let started = Instant::now();
    let (kind, port, info) = detect(&name, port, hint, NET_WAIT)?;
    let ms = started.elapsed().as_millis();
    Ok(server_json(kind, &address(&name, port), false, &json!({}), Ok((info, ms))))
}

// Verifies the address again and saves it. The machine is on, with its models, until the person turns it off.
#[tauri::command]
pub async fn local_machine_add(app: AppHandle, host: String, kind: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        let mut server = match check(&host, &kind) { Ok(server) => server, Err(error) => return problem(error) };
        let (kind, addr) = (Kind::from_key(server["kind"].as_str().unwrap_or("")).unwrap(), server["addr"].as_str().unwrap_or("").to_owned());
        let settings = settings_of(&app);
        if known(&settings, kind, &addr) { return json!({"error": "exists", "detail": addr}); }
        let added = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
        let saved = change(&app, |local| {
            let list = local.entry("machines").or_insert_with(|| json!([]));
            if let Some(list) = list.as_array_mut() { list.push(json!({"addr": addr, "kind": kind.key(), "added": added})); }
        });
        if let Err(error) = saved { return json!({"error": "failed", "detail": error}); }
        server["added"] = json!(added);
        json!({"server": server})
    }).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

// Puts a machine back as it was, for Undo after Remove: no check, since the machine may be off for the moment.
#[tauri::command]
pub fn local_machine_restore(app: AppHandle, kind: String, addr: String, added: u64) -> Result<(), String> {
    let kind = Kind::from_key(&kind).ok_or_else(|| crate::i18n::t("error.invalid-request", &[]))?;
    let (host, Some(port)) = parse_host(&addr).map_err(|_| crate::i18n::t("error.invalid-request", &[]))? else { return Err(crate::i18n::t("error.invalid-request", &[])) };
    let addr = address(&host, port);
    if known(&settings_of(&app), kind, &addr) { return Ok(()); }
    change(&app, |local| {
        if let Some(list) = local.entry("machines").or_insert_with(|| json!([])).as_array_mut() { list.push(json!({"addr": addr, "kind": kind.key(), "added": added})); }
    })
}

// Takes a machine out of Deck. Its on/off entries go with it; the machine itself is untouched.
#[tauri::command]
pub fn local_machine_remove(app: AppHandle, kind: String, addr: String) -> Result<(), String> {
    let kind = Kind::from_key(&kind).ok_or_else(|| crate::i18n::t("error.invalid-request", &[]))?;
    let id = server_id(kind, &addr);
    let prefix = format!("{id}/");
    change(&app, |local| {
        if let Some(list) = local.get_mut("machines").and_then(Value::as_array_mut) { list.retain(|machine| !(machine["addr"] == addr && machine["kind"] == kind.key())); }
        if let Some(off) = local.get_mut("off").and_then(Value::as_array_mut) { off.retain(|entry| entry.as_str().is_some_and(|entry| entry != id && !entry.starts_with(&prefix))); }
    })
}

// The models of one server, to refresh a row without a full scan.
#[tauri::command]
pub async fn local_models_list(app: AppHandle, kind: String, addr: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        let settings = settings_of(&app);
        let Some(kind) = Kind::from_key(&kind) else { return json!({"error": "invalid"}) };
        let Ok((host, Some(port))) = parse_host(&addr) else { return json!({"error": "invalid"}) };
        let addr = address(&host, port);
        if !known(&settings, kind, &addr) { return json!({"error": "invalid"}); }
        let local = addr == address(PC_HOST, kind.port());
        json!({"server": server_json(kind, &addr, local, &settings, timed(kind, &host, port, if local { PC_WAIT } else { NET_WAIT }))})
    }).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

// Turns a server (its id) or one of its models (its ref) on or off for the Deck AI features.
#[tauri::command]
pub fn local_use_set(app: AppHandle, id: String, on: bool) -> Result<(), String> {
    let known_id = parse_ref(&id).is_some() || id.split_once('@').is_some_and(|(kind, addr)| Kind::from_key(kind).is_some() && parse_host(addr).is_ok_and(|(_, port)| port.is_some()));
    if !known_id { return Err(crate::i18n::t("error.invalid-request", &[])); }
    change(&app, |local| {
        let off = local.entry("off").or_insert_with(|| json!([]));
        let Some(off) = off.as_array_mut() else { return };
        off.retain(|entry| *entry != id);
        if !on { off.push(json!(id)); }
    })
}

// ---- Download models: search Hugging Face for GGUF repositories, and pull one through Ollama ----

// (connect, total) seconds for huggingface.co.
const HF_WAIT: (u64, u64) = (5, 15);
const GIB: u64 = 1 << 30;

// A search the person typed: single spaces, 1 to 100 characters, no control characters.
pub fn valid_query(query: &str) -> Option<String> {
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    (!query.is_empty() && query.chars().count() <= 100 && !query.contains(char::is_control)).then_some(query)
}

// owner/name, each part of letters, digits, `.`, `_` and `-`, not starting with a dot.
pub fn valid_repo(repo: &str) -> bool {
    let part = |part: &str| (1..=96).contains(&part.len()) && !part.starts_with('.') && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    repo.split_once('/').is_some_and(|(owner, name)| part(owner) && part(name))
}

// A quantization tag as Ollama takes it after the colon: Q4_K_M, IQ4_NL, UD-Q4_K_XL, F16.
pub fn valid_quant(quant: &str) -> bool {
    (1..=40).contains(&quant.len()) && quant.starts_with(|c: char| c.is_ascii_alphanumeric()) && quant.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[derive(Debug, PartialEq)]
pub struct Repo {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
}

// GET /api/models?search=..&filter=gguf&sort=downloads&limit=20: an array of {"id", "downloads", "likes", "private", "gated", ...}.
// Private and gated repositories need a token to download, so they are left out.
pub fn parse_search(body: &str) -> Option<Vec<Repo>> {
    let reply: Value = serde_json::from_str(body).ok()?;
    Some(reply.as_array()?.iter().filter_map(|model| {
        let id = model["id"].as_str().or_else(|| model["modelId"].as_str())?;
        let open = model["private"].as_bool() != Some(true) && matches!(model["gated"], Value::Null | Value::Bool(false));
        (valid_repo(id) && open).then(|| Repo { id: id.to_owned(), downloads: model["downloads"].as_u64().unwrap_or(0), likes: model["likes"].as_u64().unwrap_or(0) })
    }).collect())
}

fn is_quant(segment: &str) -> bool {
    let upper = segment.to_ascii_uppercase();
    ["F16", "BF16", "F32", "MXFP4"].contains(&upper.as_str())
        || ["Q", "IQ"].iter().any(|prefix| upper.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())))
}

// The quantization a GGUF file name ends with: "Qwen3-8B-Q4_K_M.gguf" is Q4_K_M, "Qwen3-8B-UD-Q4_K_XL.gguf" is UD-Q4_K_XL. None for
// files that are not a whole model: vision projectors (mmproj) and shards (-00001-of-00002).
pub fn quant_of(file: &str) -> Option<String> {
    let stem = file.strip_suffix(".gguf").or_else(|| file.strip_suffix(".GGUF"))?;
    if stem.to_ascii_lowercase().starts_with("mmproj") || stem.contains("-of-") { return None; }
    let mut starts = vec![0];
    starts.extend(stem.char_indices().filter(|(_, c)| *c == '-' || *c == '.').map(|(index, _)| index + 1));
    for (n, &start) in starts.iter().enumerate() {
        if !is_quant(stem[start..].split(['-', '.']).next().unwrap_or("")) { continue; }
        let from = if n > 0 && stem[starts[n - 1]..start - 1].eq_ignore_ascii_case("UD") { starts[n - 1] } else { start };
        return valid_quant(&stem[from..]).then(|| stem[from..].to_owned());
    }
    None
}

#[derive(Debug, PartialEq)]
pub struct GgufFile {
    pub quant: String,
    pub size: u64,
}

// GET /api/models/<repo>/tree/main: an array of {"type": "file", "path", "size"}, with sizes and no extra flag (the repo's "siblings"
// field has none unless asked with blobs=true). Only top-level single-file GGUFs, smallest first, one per quantization.
pub fn parse_files(body: &str) -> Option<Vec<GgufFile>> {
    let reply: Value = serde_json::from_str(body).ok()?;
    let mut files: Vec<GgufFile> = Vec::new();
    for entry in reply.as_array()? {
        let (Some(path), Some(size)) = (entry["path"].as_str(), entry["size"].as_u64()) else { continue };
        let Some(quant) = quant_of(path).filter(|_| entry["type"] == "file" && !path.contains('/')) else { continue };
        if !files.iter().any(|file| file.quant == quant) { files.push(GgufFile { quant, size }); }
    }
    files.sort_by_key(|file| file.size);
    Some(files)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Gpu,
    Ram,
}

impl Fit {
    fn key(self) -> &'static str { match self { Fit::Gpu => "gpu", Fit::Ram => "ram" } }
}

// Where a model of `size` bytes runs: in the GPU with a fifth to spare for the context, else in RAM with 4 GiB left for Windows and the
// context (a MoE or a partial offload then runs partly on the CPU, slower), else nowhere. Unknown memory (0) fits nothing.
pub fn fit(size: u64, vram: u64, ram: u64) -> Option<Fit> {
    if vram > 0 && size as f64 * 1.2 <= vram as f64 { Some(Fit::Gpu) } else if ram > 0 && size + 4 * GIB <= ram { Some(Fit::Ram) } else { None }
}

pub struct Recommended {
    pub name: &'static str,
    pub repo: &'static str,
    pub quant: &'static str,
    // The quant's file, in bytes, approximately.
    pub size: u64,
    // The locale key suffix of what it is for: settings.local.rec.note.<note>.
    pub note: &'static str,
}

// Well-known small GGUF models. Each repo exists on huggingface.co and has a file for its quant (checked Dec 2026).
pub const RECOMMENDED: [Recommended; 8] = [
    Recommended { name: "Qwen3 1.7B", repo: "unsloth/Qwen3-1.7B-GGUF", quant: "Q4_K_M", size: 1_110_000_000, note: "fast" },
    Recommended { name: "Llama 3.2 3B Instruct", repo: "bartowski/Llama-3.2-3B-Instruct-GGUF", quant: "Q4_K_M", size: 2_020_000_000, note: "fast" },
    Recommended { name: "Qwen3 4B", repo: "unsloth/Qwen3-4B-GGUF", quant: "Q4_K_M", size: 2_500_000_000, note: "fast" },
    Recommended { name: "Qwen3 8B", repo: "unsloth/Qwen3-8B-GGUF", quant: "Q4_K_M", size: 5_030_000_000, note: "general" },
    Recommended { name: "Gemma 3 12B", repo: "unsloth/gemma-3-12b-it-GGUF", quant: "Q4_K_M", size: 7_300_000_000, note: "general" },
    Recommended { name: "Qwen3 14B", repo: "unsloth/Qwen3-14B-GGUF", quant: "Q4_K_M", size: 9_000_000_000, note: "general" },
    Recommended { name: "gpt-oss 20B", repo: "unsloth/gpt-oss-20b-GGUF", quant: "Q4_K_M", size: 11_620_000_000, note: "agent" },
    Recommended { name: "Qwen3 Coder 30B A3B", repo: "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF", quant: "Q4_K_M", size: 18_560_000_000, note: "coder" },
];

// What fits this PC, the biggest first, at most six.
pub fn recommended_for(vram: u64, ram: u64) -> Vec<(&'static Recommended, Fit)> {
    let mut fits: Vec<_> = RECOMMENDED.iter().filter_map(|model| Some((model, fit(model.size, vram, ram)?))).collect();
    fits.sort_by_key(|(model, _)| std::cmp::Reverse(model.size));
    fits.truncate(6);
    fits
}

// The biggest dedicated GPU's name and VRAM, the RAM, from the same reading as the performance suggestion.
fn hardware() -> (Option<String>, u64, u64) {
    let machine = crate::procs::perf_machine();
    let gpu = machine["gpus"].as_array().into_iter().flatten().max_by_key(|gpu| gpu["vram_bytes"].as_u64().unwrap_or(0));
    (gpu.and_then(|gpu| text(&gpu["name"])), gpu.and_then(|gpu| gpu["vram_bytes"].as_u64()).unwrap_or(0), machine["ram_bytes"].as_u64().unwrap_or(0))
}

fn hf_get(url: &str) -> Result<String, Fail> { request(url, None, HF_WAIT, None, false) }

// Searches the public Hugging Face API for GGUF repositories, the most downloaded first: {"repos": [{id, downloads, likes}]}.
#[tauri::command]
pub async fn local_hf_search(query: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(query) = valid_query(&query) else { return json!({"error": "invalid"}) };
        let url = format!("https://huggingface.co/api/models?search={}&filter=gguf&sort=downloads&limit=20", encode(&query));
        match hf_get(&url).and_then(|body| parse_search(&body).ok_or_else(|| fail("failed", "unexpected reply"))) {
            Ok(repos) => json!({"repos": repos.iter().map(|repo| json!({"id": repo.id, "downloads": repo.downloads, "likes": repo.likes})).collect::<Vec<_>>()}),
            Err(error) => problem(error),
        }
    }).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

// The GGUF files of one repository with their sizes: {"files": [{quant, size}]}.
#[tauri::command]
pub async fn local_hf_files(repo: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        if !valid_repo(&repo) { return json!({"error": "invalid"}); }
        match hf_get(&format!("https://huggingface.co/api/models/{repo}/tree/main")).and_then(|body| parse_files(&body).ok_or_else(|| fail("failed", "unexpected reply"))) {
            Ok(files) => json!({"files": files.iter().map(|file| json!({"quant": file.quant, "size": file.size})).collect::<Vec<_>>()}),
            Err(error) => problem(error),
        }
    }).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

// This PC's hardware and the recommended models that fit it: {"hardware": {gpu, vram, ram}, "items": [{name, repo, quant, size, note, fit}]}.
#[tauri::command]
pub async fn local_recommended() -> Value {
    tauri::async_runtime::spawn_blocking(|| {
        let (gpu, vram, ram) = hardware();
        if vram == 0 && ram == 0 { return json!({"error": "hardware"}); }
        json!({"hardware": {"gpu": gpu, "vram": vram, "ram": ram}, "items": recommended_for(vram, ram).iter().map(|(model, fit)| {
            json!({"name": model.name, "repo": model.repo, "quant": model.quant, "size": model.size, "note": model.note, "fit": fit.key()})
        }).collect::<Vec<_>>()})
    }).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

// One line of Ollama's /api/pull stream: {"status", "digest", "total", "completed"}, {"status": "success"} at the end, or {"error"}.
#[derive(Debug, PartialEq)]
pub enum Pull {
    Progress { status: String, completed: u64, total: u64 },
    Success,
    Failed(String),
    Other,
}

pub fn parse_pull_line(line: &str) -> Pull {
    let Ok(reply) = serde_json::from_str::<Value>(line) else { return Pull::Other };
    if let Some(message) = text(&reply["error"]) { return Pull::Failed(message); }
    match reply["status"].as_str() {
        Some("success") => Pull::Success,
        Some(status) => Pull::Progress { status: status.to_owned(), completed: reply["completed"].as_u64().unwrap_or(0), total: reply["total"].as_u64().unwrap_or(0) },
        None => Pull::Other,
    }
}

// The pulls running now, by "repo:quant", with the flag that stops each.
static PULLS: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

// POST /api/pull to Ollama on this PC and follows its stream, sending local:pull [key, status, completed, total] as it goes. Closing
// the connection cancels the pull; Ollama resumes a cancelled pull where it left off.
fn pull(app: &AppHandle, model: &str, key: &str, stopped: &AtomicBool) -> Result<(), Fail> {
    let mut command = crate::update::curl();
    // Ends when the stream stalls for two minutes, not when it takes long: a model is several GB.
    command.args(["-sS", "-N", "--noproxy", "*", "--connect-timeout", "2", "-y", "120", "-Y", "1", "-A", "frugal-deck", "-X", "POST", "-H", "Content-Type: application/json", "--data-binary", "@-"]);
    let mut child = command.arg(format!("http://{PC_HOST}:{OLLAMA_PORT}/api/pull")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|error| fail("failed", error.to_string()))?;
    if let Some(mut stdin) = child.stdin.take() { let _ = stdin.write_all(json!({"model": model, "stream": true}).to_string().as_bytes()); }
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let errors = std::thread::spawn(move || { let mut bytes = Vec::new(); if let Some(mut pipe) = stderr { let _ = pipe.read_to_end(&mut bytes); } bytes });
    let (sender, lines) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        if let Some(pipe) = stdout { for line in std::io::BufRead::lines(std::io::BufReader::new(pipe)).map_while(Result::ok) { if sender.send(line).is_err() { break; } } }
    });
    let (mut done, mut failure, mut sent) = (false, None, Instant::now() - Duration::from_secs(1));
    loop {
        if stopped.load(Ordering::Relaxed) { failure = Some(fail("stopped", "")); break; }
        match lines.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => match parse_pull_line(&line) {
                Pull::Success => done = true,
                Pull::Failed(message) => { failure = Some(fail("http", message)); break; }
                Pull::Progress { status, completed, total } if sent.elapsed() >= Duration::from_millis(150) => {
                    sent = Instant::now();
                    let _ = app.emit("local:pull", json!([key, status, completed, total]));
                }
                _ => {}
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if failure.is_some() { let _ = child.kill(); }
    let status = child.wait().map_err(|error| fail("failed", error.to_string()))?;
    let stderr = String::from_utf8_lossy(&errors.join().unwrap_or_default()).trim().to_owned();
    match failure {
        Some(error) => Err(error),
        None if done => Ok(()),
        None => Err(fail(match status.code() { Some(28) => "timeout", Some(7) => "refused", _ => "failed" }, stderr)),
    }
}

// Downloads hf.co/<repo>:<quant> through Ollama on this PC: {"ok": true} when it is in Ollama, or {"error", "detail"}.
#[tauri::command]
pub async fn local_pull(app: AppHandle, repo: String, quant: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        if !valid_repo(&repo) || !valid_quant(&quant) { return json!({"error": "invalid"}); }
        let key = format!("{repo}:{quant}");
        let stopped = Arc::new(AtomicBool::new(false));
        {
            let mut pulls = PULLS.lock().unwrap();
            if pulls.iter().any(|(running, _)| *running == key) { return json!({"error": "busy"}); }
            pulls.push((key.clone(), stopped.clone()));
        }
        let result = pull(&app, &format!("hf.co/{key}"), &key, &stopped);
        PULLS.lock().unwrap().retain(|(running, _)| *running != key);
        result.map_or_else(problem, |()| json!({"ok": true}))
    }).await.unwrap_or_else(|error| json!({"error": "failed", "detail": error.to_string()}))
}

#[tauri::command]
pub fn local_pull_cancel(repo: String, quant: String) {
    let key = format!("{repo}:{quant}");
    for (running, stopped) in PULLS.lock().unwrap().iter() { if *running == key { stopped.store(true, Ordering::Relaxed); } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[test]
    fn hosts_are_validated() {
        assert_eq!(parse_host("192.168.1.40:11434").unwrap(), ("192.168.1.40".to_owned(), Some(11434)));
        assert_eq!(parse_host(" Studio-PC.local ").unwrap(), ("studio-pc.local".to_owned(), None));
        assert_eq!(parse_host("gpu-box:1").unwrap(), ("gpu-box".to_owned(), Some(1)));
        assert_eq!(parse_host("localhost:65535").unwrap().1, Some(65535));
        assert_eq!(parse_host("[::1]:11434").unwrap(), ("[::1]".to_owned(), Some(11434)));
        assert_eq!(parse_host("[fe80::1]").unwrap(), ("[fe80::1]".to_owned(), None));
        for bad in ["", "  ", "http://host", "host/path", "host:11434/api", "user:pass@host", "user@host", "host?x=1", "host#x", "ho st", "host:", "host:0", "host:65536", "host:99999999", "host:12a", "host:1:2",
            "999.1.1.1", "1.2.3", "-host", "host-", "a..b", "host.", ".host", "ho_st", "[::1", "[::1]x", "[nope]:1", "::1", "ü.local", "host\\share", &"a".repeat(300)] {
            assert_eq!(parse_host(bad).map_err(|error| error.code), Err("invalid"), "{bad:?}");
        }
    }

    #[test]
    fn ollama_replies_are_parsed() {
        assert_eq!(parse_ollama_version(r#"{"version":"0.17.1"}"#), Some("0.17.1".to_owned()));
        assert_eq!(parse_ollama_version(r#"{"data":[]}"#), None);
        assert_eq!(parse_ollama_version("<html>"), None);
        let tags = r#"{"models":[
            {"name":"qwen3:8b","model":"qwen3:8b","size":5225376047,"digest":"x","details":{"format":"gguf","family":"qwen3","parameter_size":"8.2B","quantization_level":"Q4_K_M"}},
            {"name":"nomic-embed-text:latest","size":274302450,"details":{"parameter_size":"137M","quantization_level":"F16"}},
            {"model":"llama3.2:3b","size":2019393189},
            {"size":1}]}"#;
        assert_eq!(parse_ollama_models(tags).unwrap(), vec![
            ModelInfo { name: "qwen3:8b".into(), size: Some(5225376047), quant: Some("Q4_K_M".into()), params: Some("8.2B".into()) },
            ModelInfo { name: "llama3.2:3b".into(), size: Some(2019393189), quant: None, params: None },
        ]);
        assert_eq!(parse_ollama_models(r#"{"models":[]}"#).unwrap(), vec![]);
        assert_eq!(parse_ollama_models(r#"{"data":[]}"#), None);
        assert_eq!(parse_ollama_chat(r#"{"model":"m","message":{"role":"assistant","content":"{\"summary\":\"x\"}"},"done":true}"#), Some(r#"{"summary":"x"}"#.to_owned()));
        assert_eq!(parse_ollama_chat(r#"{"message":{"content":""}}"#), None);
        assert_eq!(server_error(r#"{"error":"model 'x' not found"}"#), Some("model 'x' not found".to_owned()));
    }

    #[test]
    fn old_ollama_versions_carry_the_cve() {
        for old in ["0.16.2", "0.17.0", "0.9.9", "0.16.2-rc1", "v0.12.0", "0.17", "0", "0.17.0+build5"] { assert!(has_cve(old), "{old}"); }
        for fixed in ["0.17.1", "0.17.1-rc1", "0.17.2", "0.18.0", "1.0.0", "0.100.0", "v1.2"] { assert!(!has_cve(fixed), "{fixed}"); }
        for unknown in ["", "dev", "unknown", "0.x.1", "1.2.3.4", "-rc1", "0..1"] { assert!(!has_cve(unknown), "{unknown:?}"); }
        let at = |version: &str| server_json(Kind::Ollama, "127.0.0.1:11434", true, &json!({}), Ok((Info { version: Some(version.into()), models: vec![] }, 5)));
        assert_eq!(at("0.16.2")["cve"], "CVE-2026-7482");
        assert!(at("0.17.1").get("cve").is_none());
        let studio = server_json(Kind::LlamaCpp, "127.0.0.1:8080", true, &json!({}), Ok((Info { version: Some("0.1.0".into()), models: vec![] }, 5)));
        assert!(studio.get("cve").is_none());
    }

    #[test]
    fn llamacpp_replies_are_parsed() {
        assert_eq!(parse_llamacpp_version(r#"{"build_info":"b6420-1a2b3c4","total_slots":1}"#), Some("b6420-1a2b3c4".to_owned()));
        assert_eq!(parse_llamacpp_version(r#"{"total_slots":1}"#), None);
        assert_eq!(parse_llamacpp_version("<html>"), None);
    }

    #[test]
    fn llamacpp_props_are_told_apart() {
        assert!(is_llamacpp_props(r#"{"build_info":"b6420","total_slots":1}"#));
        assert!(is_llamacpp_props(r#"{"default_generation_settings":{}}"#));
        assert!(!is_llamacpp_props(r#"{"data":[]}"#));
        assert!(!is_llamacpp_props("<html>"));
    }

    #[test]
    fn openai_replies_are_parsed() {
        let models = r#"{"object":"list","data":[{"id":"qwen/qwen3-8b","object":"model","owned_by":"organization_owner"},{"id":"text-embedding-nomic-embed-text-v1.5","object":"model"},{"object":"model"}]}"#;
        assert_eq!(parse_openai_models(models).unwrap(), vec![ModelInfo { name: "qwen/qwen3-8b".into(), size: None, quant: None, params: None }]);
        assert_eq!(parse_openai_models(r#"{"data":[]}"#).unwrap(), vec![]);
        assert_eq!(parse_openai_models(r#"{"models":[]}"#), None);
        let chat = r#"{"id":"c","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"{\"icons\":[]}"},"finish_reason":"stop"}]}"#;
        assert_eq!(parse_openai_chat(chat), Some(r#"{"icons":[]}"#.to_owned()));
        assert_eq!(parse_openai_chat(r#"{"choices":[]}"#), None);
        assert_eq!(server_error(r#"{"error":{"message":"No models loaded.","type":"invalid_request_error"}}"#), Some("No models loaded.".to_owned()));
    }

    #[test]
    fn a_model_reply_is_read_as_json_even_when_wrapped() {
        assert_eq!(reply_json(r#"{"a":1}"#), Some(json!({"a": 1})));
        assert_eq!(reply_json("```json\n{\"a\":1}\n```"), Some(json!({"a": 1})));
        assert_eq!(reply_json("Here: {\"a\":{\"b\":2}} done"), Some(json!({"a": {"b": 2}})));
        assert_eq!(reply_json("no json"), None);
        assert_eq!(reply_json("} {"), None);
    }

    #[test]
    fn model_refs_round_trip_and_reject_junk() {
        let reference = model_ref(Kind::Ollama, "192.168.1.40:11434", "hf.co/user/repo:Q4_K_M");
        assert_eq!(parse_ref(&reference), Some(LocalRef { kind: Kind::Ollama, addr: "192.168.1.40:11434".into(), model: "hf.co/user/repo:Q4_K_M".into() }));
        assert_eq!(parse_ref("lmstudio@127.0.0.1:1234/qwen/qwen3-8b").unwrap().model, "qwen/qwen3-8b");
        assert_eq!(Kind::from_key("llamacpp"), Some(Kind::LlamaCpp));
        assert_eq!((Kind::LlamaCpp.key(), Kind::LlamaCpp.port()), ("llamacpp", 8080));
        let reference = model_ref(Kind::LlamaCpp, "127.0.0.1:8080", "gpt-oss-20b");
        assert_eq!(reference, "llamacpp@127.0.0.1:8080/gpt-oss-20b");
        assert_eq!(parse_ref(&reference), Some(LocalRef { kind: Kind::LlamaCpp, addr: "127.0.0.1:8080".into(), model: "gpt-oss-20b".into() }));
        assert_eq!(parse_ref("llamacpp@127.0.0.1/gpt"), None);
        for bad in ["haiku", "local", "ollama@host/model", "ollama@127.0.0.1:11434", "ollama@127.0.0.1:11434/", "other@127.0.0.1:1/m", "ollama@http://x:1/m", "ollama@127.0.0.1:11434/a\nb", "@127.0.0.1:1/m"] {
            assert_eq!(parse_ref(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn ollama_host_exposure() {
        for open in ["0.0.0.0", "0.0.0.0:11434", "http://0.0.0.0:11434", "192.168.1.5:11434", "[::]:11434", "::", "my-pc.local", "https://example.com:443/"] { assert!(exposes(open), "{open}"); }
        for closed in ["", "  ", "127.0.0.1", "127.0.0.1:11434", "localhost", "localhost:11434", "http://localhost:11434", "[::1]:11434", "127.1.2.3"] { assert!(!exposes(closed), "{closed:?}"); }
    }

    #[test]
    fn offered_models_need_a_known_server_that_is_on() {
        let settings = json!({"localModels": {"machines": [{"addr": "192.168.1.40:11434", "kind": "ollama", "added": 1}, {"addr": "bad host", "kind": "ollama"}],
            "off": ["ollama@127.0.0.1:11434/hidden:1b", "lmstudio@127.0.0.1:1234"]}});
        let local = |text: &str| parse_ref(text).unwrap();
        let listed = [ModelInfo { name: "qwen3:8b".into(), size: None, quant: None, params: None }];
        assert!(offered(&settings, &local("ollama@127.0.0.1:11434/qwen3:8b"), Some(&listed)));
        assert!(offered(&settings, &local("ollama@192.168.1.40:11434/qwen3:8b"), Some(&listed)));
        // Not listed any more, turned off, or its server turned off.
        assert!(!offered(&settings, &local("ollama@127.0.0.1:11434/gone:1b"), Some(&listed)));
        assert!(!offered(&settings, &local("ollama@127.0.0.1:11434/hidden:1b"), None));
        assert!(!offered(&settings, &local("lmstudio@127.0.0.1:1234/m"), None));
        // A machine that was never added, or removed.
        assert!(!offered(&settings, &local("ollama@192.168.1.99:11434/qwen3:8b"), Some(&listed)));
        assert!(!offered(&settings, &local("lmstudio@192.168.1.40:11434/qwen3:8b"), Some(&listed)));
        // A server that did not answer keeps the choice; the call fails and the fallback applies.
        assert!(offered(&settings, &local("ollama@192.168.1.40:11434/qwen3:8b"), None));
        assert_eq!(machines(&settings).len(), 1);
    }

    // One request, one canned answer per path, on a free local port.
    fn serve(routes: Vec<(&'static str, &'static str, u16)>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) <= 2 { break; }
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") { length = value.trim().parse().unwrap_or(0); }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let (reply, status) = routes.iter().find(|(route, _, _)| *route == path).map_or(("{}", 404), |(_, reply, status)| (*reply, *status));
                let _ = write!(reader.get_mut(), "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
            }
        });
        port
    }

    #[test]
    fn a_server_is_found_and_asked_over_http() {
        let ollama = serve(vec![
            ("/api/version", r#"{"version":"0.17.1"}"#, 200),
            ("/api/tags", r#"{"models":[{"name":"qwen3:8b","size":5,"details":{"parameter_size":"8B","quantization_level":"Q4_K_M"}}]}"#, 200),
            ("/api/chat", r#"{"message":{"role":"assistant","content":"{\"summary\":\"ok\"}"}}"#, 200),
        ]);
        let (kind, port, info) = detect("127.0.0.1", Some(ollama), None, PC_WAIT).unwrap();
        assert_eq!((kind, port, info.version.as_deref(), info.models.len()), (Kind::Ollama, ollama, Some("0.17.1"), 1));
        let choice = LocalRef { kind: Kind::Ollama, addr: address("127.0.0.1", ollama), model: "qwen3:8b".into() };
        let schema = json!({"type": "object", "properties": {"summary": {"type": "string"}}});
        assert_eq!(ask(&choice, &schema, "Summarize.", "text", &AtomicBool::new(false), 5000).unwrap(), json!({"summary": "ok"}));

        let studio = serve(vec![
            ("/v1/models", r#"{"data":[{"id":"qwen/qwen3-8b"}]}"#, 200),
            ("/v1/chat/completions", r#"{"error":{"message":"No models loaded."}}"#, 400),
        ]);
        let (kind, _, info) = detect("127.0.0.1", Some(studio), Some(Kind::LmStudio), PC_WAIT).unwrap();
        assert_eq!((kind, info.models[0].name.as_str()), (Kind::LmStudio, "qwen/qwen3-8b"));
        // Auto-detect on a port that only LM Studio answers.
        assert_eq!(detect("127.0.0.1", Some(studio), None, PC_WAIT).unwrap().0, Kind::LmStudio);
        let server = serve(vec![
            ("/v1/models", r#"{"data":[{"id":"gpt-oss-20b"}]}"#, 200),
            ("/props", r#"{"build_info":"b6420-1a2b3c4"}"#, 200),
            ("/v1/chat/completions", r#"{"choices":[{"message":{"content":"{\"summary\":\"ok\"}"}}]}"#, 200),
        ]);
        let (kind, _, info) = detect("127.0.0.1", Some(server), Some(Kind::LlamaCpp), PC_WAIT).unwrap();
        assert_eq!((kind, info.version.as_deref(), info.models[0].name.as_str()), (Kind::LlamaCpp, Some("b6420-1a2b3c4"), "gpt-oss-20b"));
        let llama = LocalRef { kind: Kind::LlamaCpp, addr: address("127.0.0.1", server), model: "gpt-oss-20b".into() };
        assert_eq!(ask(&llama, &schema, "Summarize.", "text", &AtomicBool::new(false), 5000).unwrap(), json!({"summary": "ok"}));
        let bare = serve(vec![("/v1/models", r#"{"data":[{"id":"m"}]}"#, 200)]);
        assert_eq!(detect("127.0.0.1", Some(bare), Some(Kind::LlamaCpp), PC_WAIT).unwrap().2.version, None);
        let failing = LocalRef { kind: Kind::LmStudio, addr: address("127.0.0.1", studio), model: "qwen/qwen3-8b".into() };
        let error = ask(&failing, &schema, "Summarize.", "text", &AtomicBool::new(false), 5000).unwrap_err();
        assert!(error.contains("No models loaded."), "{error}");

        // Nothing listens on a port that was just released.
        let closed = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        assert!(["refused", "timeout"].contains(&detect("127.0.0.1", Some(closed), None, PC_WAIT).unwrap_err().code));
        // A server that answers, but not as Ollama.
        let other = serve(vec![("/api/version", "<html>", 200)]);
        assert_eq!(detect("127.0.0.1", Some(other), Some(Kind::Ollama), PC_WAIT).unwrap_err().code, "none");
    }
    #[test]
    fn search_and_repo_strings_are_validated() {
        assert_eq!(valid_query("  qwen3   coder "), Some("qwen3 coder".to_owned()));
        assert_eq!(valid_query("llama 3.2 ü"), Some("llama 3.2 ü".to_owned()));
        for bad in ["", "   ", "a\u{0}b", "a\u{7f}", &"x".repeat(101)] { assert_eq!(valid_query(bad), None, "{bad:?}"); }
        assert_eq!(encode("qwen3 coder&x=1/ü"), "qwen3%20coder%26x%3D1%2F%C3%BC");
        for good in ["unsloth/Qwen3-8B-GGUF", "bartowski/Llama-3.2-3B-Instruct-GGUF", "a/b", "A_b.c-d/E.f_g-1"] { assert!(valid_repo(good), "{good}"); }
        for bad in ["", "owner", "owner/", "/name", "a/b/c", "../x", "a/..", ".a/b", "a/.b", "a b/c", "a/b?x=1", "a/b#x", "a/b\\c", "a/b\n", "ü/x", "http://a/b", &format!("{}/x", "a".repeat(97))] { assert!(!valid_repo(bad), "{bad:?}"); }
        for good in ["Q4_K_M", "IQ4_NL", "UD-Q4_K_XL", "F16", "q8_0"] { assert!(valid_quant(good), "{good}"); }
        for bad in ["", "-Q4", "Q4 K", "Q4/K", "Q4:K", "Q4\n", &"Q".repeat(41)] { assert!(!valid_quant(bad), "{bad:?}"); }
    }

    #[test]
    fn a_search_response_is_parsed() {
        // The shape huggingface.co/api/models answers, trimmed to what matters (Dec 2026).
        let body = r#"[
            {"_id":"1","id":"unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF","likes":1232,"private":false,"downloads":1334463,"tags":["gguf"],"pipeline_tag":"text-generation","modelId":"unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF"},
            {"id":"bartowski/Qwen3-8B-GGUF","likes":7,"downloads":96000,"gated":false},
            {"modelId":"old/Style-GGUF","downloads":5},
            {"id":"secret/Private-GGUF","private":true,"downloads":9},
            {"id":"meta/Gated-GGUF","gated":"auto","downloads":9},
            {"id":"not a repo","downloads":9},
            {"likes":1}]"#;
        assert_eq!(parse_search(body).unwrap(), vec![
            Repo { id: "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF".into(), downloads: 1334463, likes: 1232 },
            Repo { id: "bartowski/Qwen3-8B-GGUF".into(), downloads: 96000, likes: 7 },
            Repo { id: "old/Style-GGUF".into(), downloads: 5, likes: 0 },
        ]);
        assert_eq!(parse_search("[]").unwrap(), vec![]);
        assert_eq!(parse_search(r#"{"error":"Rate limit"}"#), None);
        assert_eq!(parse_search("<html>"), None);
    }

    #[test]
    fn gguf_files_are_listed_with_their_quantization() {
        assert_eq!(quant_of("Qwen3-8B-Q4_K_M.gguf").as_deref(), Some("Q4_K_M"));
        assert_eq!(quant_of("Qwen3-8B-UD-Q4_K_XL.gguf").as_deref(), Some("UD-Q4_K_XL"));
        assert_eq!(quant_of("Llama-3.2-3B-Instruct-IQ3_M.gguf").as_deref(), Some("IQ3_M"));
        assert_eq!(quant_of("Qwen3-8B-BF16.gguf").as_deref(), Some("BF16"));
        assert_eq!(quant_of("gpt-oss-20b-F16.gguf").as_deref(), Some("F16"));
        assert_eq!(quant_of("model.Q8_0.gguf").as_deref(), Some("Q8_0"));
        for none in ["mmproj-F16.gguf", "Qwen3-8B-Q4_K_M-00001-of-00002.gguf", "README.md", "Qwen3-8B.gguf", "Qwen3-8B-Q4_K_M.bin", ".gitattributes"] { assert_eq!(quant_of(none), None, "{none}"); }
        // GET /api/models/<repo>/tree/main, as answered.
        let body = r#"[
            {"type":"file","oid":"e4","size":3083,"path":".gitattributes"},
            {"type":"file","oid":"6e","size":16388044384,"lfs":{"oid":"5e","size":16388044384,"pointerSize":136},"path":"Qwen3-8B-BF16.gguf"},
            {"type":"file","oid":"cb","size":5027784512,"path":"Qwen3-8B-Q4_K_M.gguf"},
            {"type":"file","oid":"c3","size":4793624384,"path":"Qwen3-8B-IQ4_NL.gguf"},
            {"type":"file","oid":"aa","size":850000000,"path":"mmproj-F16.gguf"},
            {"type":"file","oid":"bb","size":9,"path":"Qwen3-8B-Q8_0-00001-of-00002.gguf"},
            {"type":"directory","oid":"dd","size":0,"path":"BF16"},
            {"type":"file","oid":"ee","size":7,"path":"BF16/Qwen3-8B-BF16-00001-of-00002.gguf"},
            {"type":"file","oid":"ff","size":5027784512,"path":"Qwen3-8B-Q4_K_M.gguf"}]"#;
        assert_eq!(parse_files(body).unwrap(), vec![
            GgufFile { quant: "IQ4_NL".into(), size: 4793624384 },
            GgufFile { quant: "Q4_K_M".into(), size: 5027784512 },
            GgufFile { quant: "BF16".into(), size: 16388044384 },
        ]);
        assert_eq!(parse_files("[]").unwrap(), vec![]);
        assert_eq!(parse_files(r#"{"error":"Repository not found"}"#), None);
    }

    #[test]
    fn recommended_models_are_filtered_by_what_fits_in_memory() {
        let gib = |n: u64| n * GIB;
        // A 5.03 GB model needs 6.04 GB of VRAM (a fifth for the context), or 4 GiB spare in RAM.
        assert_eq!(fit(5_030_000_000, gib(12), gib(32)), Some(Fit::Gpu));
        assert_eq!(fit(5_030_000_000, gib(5), gib(32)), Some(Fit::Ram));
        assert_eq!(fit(5_030_000_000, gib(6), gib(32)), Some(Fit::Gpu));
        assert_eq!(fit(5_030_000_000, gib(4), 5_030_000_000 + 4 * GIB), Some(Fit::Ram));
        assert_eq!(fit(5_030_000_000, 0, gib(10)), Some(Fit::Ram));
        assert_eq!(fit(5_030_000_000, gib(4), 5_030_000_000 + 4 * GIB - 1), None);
        assert_eq!(fit(5_030_000_000, 0, gib(8)), None);
        assert_eq!(fit(5_030_000_000, 0, 0), None);
        assert_eq!(fit(18_560_000_000, gib(12), gib(16)), None);
        // 12 GB of VRAM and 32 GB of RAM: everything fits, six of eight are shown, the biggest first.
        let big = recommended_for(gib(12), gib(32));
        assert_eq!(big.iter().map(|(model, _)| model.name).collect::<Vec<_>>(), ["Qwen3 Coder 30B A3B", "gpt-oss 20B", "Qwen3 14B", "Gemma 3 12B", "Qwen3 8B", "Qwen3 4B"]);
        assert_eq!(big.iter().map(|(_, fit)| *fit).collect::<Vec<_>>(), [Fit::Ram, Fit::Ram, Fit::Gpu, Fit::Gpu, Fit::Gpu, Fit::Gpu]);
        // 8 GB of RAM and no GPU: only the small ones.
        let small = recommended_for(0, gib(8));
        assert_eq!(small.iter().map(|(model, _)| model.name).collect::<Vec<_>>(), ["Qwen3 4B", "Llama 3.2 3B Instruct", "Qwen3 1.7B"]);
        assert!(recommended_for(0, gib(4)).is_empty());
        assert!(recommended_for(0, 0).is_empty());
        for model in &RECOMMENDED { assert!(valid_repo(model.repo) && valid_quant(model.quant) && model.size > 0, "{}", model.name); }
    }

    #[test]
    fn ollama_pull_lines_are_read() {
        assert_eq!(parse_pull_line(r#"{"status":"pulling manifest"}"#), Pull::Progress { status: "pulling manifest".into(), completed: 0, total: 0 });
        assert_eq!(parse_pull_line(r#"{"status":"pulling 6e741018","digest":"sha256:6e","total":5027784512,"completed":241970}"#), Pull::Progress { status: "pulling 6e741018".into(), completed: 241970, total: 5027784512 });
        assert_eq!(parse_pull_line(r#"{"status":"success"}"#), Pull::Success);
        assert_eq!(parse_pull_line(r#"{"error":"pull model manifest: file does not exist"}"#), Pull::Failed("pull model manifest: file does not exist".into()));
        assert_eq!(parse_pull_line("not json"), Pull::Other);
        assert_eq!(parse_pull_line("{}"), Pull::Other);
    }

    #[test]
    fn a_pull_streams_progress_and_ends_with_success() {
        let ollama = serve(vec![("/api/pull", "{\"status\":\"pulling manifest\"}\n{\"status\":\"pulling 6e\",\"total\":10,\"completed\":5}\n{\"status\":\"success\"}\n", 200)]);
        let body = request(&format!("http://127.0.0.1:{ollama}/api/pull"), Some(&json!({"model": "hf.co/a/b:Q4_K_M", "stream": true})), PC_WAIT, None, true).unwrap();
        assert_eq!(body.lines().map(parse_pull_line).last(), Some(Pull::Success));
    }
}
