// The tasks panel of a chat: its subagent transcripts and frugal's delegate jobs, polled every few seconds (main.js chat:subagents).

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

// A transcript written to within this window still reads as running.
const RUNNING_MS: f64 = 30_000.0;
// A job whose server was killed never logs its end; past delegate's longest job it is no longer running.
// "start" is the job's, not the try's: up to 3 tries, and a timeout moves the next to max (heavy 1200 s, then 1800 s twice).
// At 2100 s, Grok retries of heavy jobs still running read as failed (2026-11-23).
const STALE_S: f64 = 5400.0;

#[derive(Default)]
struct Cache {
    // A transcript is parsed again only after it changes.
    agents: HashMap<PathBuf, Value>,
    jobs: (f64, Vec<Value>),
    saved: Option<HashSet<String>>,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Commands {
    offset: u64,
    items: Vec<Value>,
    by_id: HashMap<String, usize>,
    by_task: HashMap<String, usize>,
    // Calls that matter only once their result arrives: TaskStop, Agent and MCP tools.
    pending: HashMap<String, Value>,
}

static COMMANDS: LazyLock<Mutex<HashMap<PathBuf, Commands>>> = LazyLock::new(Mutex::default);

fn ms(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64() * 1000.0
}

// JSON.stringify writes whole numbers without ".0".
fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 { json!(n as i64) } else { json!(n) }
}

// String.slice counts UTF-16 units.
fn utf16_prefix(text: &str, units: usize) -> String {
    let mut n = 0;
    text.chars().take_while(|c| { n += c.len_utf16(); n <= units }).collect()
}

#[tauri::command]
pub async fn chat_subagents(app: AppHandle, id: String, cwd: String) -> Vec<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        // has_root, like Node's isAbsolute, also takes a rooted path without a drive.
        if !crate::chat::is_uuid(&id) || !Path::new(&cwd).has_root() {
            return Vec::new();
        }
        let session = app.state::<crate::index::Index>().session(&id);
        let (home, accounts) = {
            let accounts = app.state::<Mutex<crate::accounts::Accounts>>();
            let a = accounts.lock().unwrap();
            (a.home.clone(), if session.is_some() { Vec::new() } else { a.claude_accounts() })
        };
        let mut folders = Vec::new();
        if let Some(session) = &session {
            folders.extend(Path::new(session["file"].as_str().unwrap_or_default()).parent().map(Path::to_path_buf));
        }
        // Polled every few seconds: the folder sweep only runs for a chat the index does not know yet.
        for account in accounts {
            let root = Path::new(account["configDir"].as_str().unwrap_or_default()).join("projects");
            for entry in fs::read_dir(root).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir() || kind.is_symlink()) && !folders.contains(&entry.path()) {
                    folders.push(entry.path());
                }
            }
        }
        let jobs = home.join(".frugal").join("jobs.jsonl");
        let history = home.join(".frugal-deck").join("tasks.jsonl");
        collect(&mut CACHE.lock().unwrap(), &id, &cwd, &folders, &jobs, &history)
    })
    .await
    .unwrap_or_default()
}

// Bash, PowerShell and Monitor calls of the chat's own transcript, plus agents and MCP tools it moved to the background,
// oldest first, for the Commands section; a subagent's stay in its own file.
// frugal: a task whose session closed without a notification keeps reading as running.
#[tauri::command]
pub async fn chat_commands(app: AppHandle, id: String, cwd: String) -> Vec<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        if !crate::chat::is_uuid(&id) || !Path::new(&cwd).has_root() {
            return Vec::new();
        }
        // The id alone names the transcript: the indexed cwd may differ in case or separators from the chat's (c:\ against C:\), which hid every command.
        let session = app.state::<crate::index::Index>().session(&id);
        let Some(file) = session.as_ref().and_then(|s| s["file"].as_str()) else {
            return Vec::new();
        };
        let path = PathBuf::from(file);
        let mut commands = COMMANDS.lock().unwrap();
        read_commands(commands.entry(path.clone()).or_default(), &path)
    })
    .await
    .unwrap_or_default()
}

fn read_commands(cache: &mut Commands, file: &Path) -> Vec<Value> {
    let Ok(mut f) = fs::File::open(file) else {
        return Vec::new();
    };
    let Ok(meta) = f.metadata() else {
        return Vec::new();
    };
    if meta.len() < cache.offset {
        *cache = Commands::default();
    }
    if f.seek(SeekFrom::Start(cache.offset)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    if let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') {
        let valid = &buf[..=last_nl];
        cache.offset += (last_nl + 1) as u64;
        for line in valid.split(|&b| b == b'\n') {
            let line = if line.ends_with(b"\r") { &line[..line.len() - 1] } else { line };
            if line.is_empty() {
                continue;
            }
            let Ok(record) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if record["isSidechain"] == true {
                continue;
            }
            if record["type"] == "assistant" {
                for item in record["message"]["content"].as_array().into_iter().flatten() {
                    if item["type"] == "tool_use" {
                        read_call(cache, item, &record["timestamp"]);
                    }
                }
            } else if record["type"] == "user" {
                if let Some(content) = record["message"]["content"].as_array().or_else(|| record["content"].as_array()) {
                    for item in content {
                        if item["type"] == "tool_result" {
                            read_result(cache, item, &record["toolUseResult"]);
                        }
                    }
                } else if record["origin"]["kind"] == "task-notification" {
                    read_notifications(cache, record["message"]["content"].as_str().unwrap_or_default());
                }
            } else if record["type"] == "attachment" {
                let attachment = &record["attachment"];
                if attachment["type"] == "queued_command" && attachment["commandMode"] == "task-notification" {
                    read_notifications(cache, attachment["prompt"].as_str().unwrap_or_default());
                }
            }
        }
    }
    // Background work still running stays listed however old it is.
    let start = cache.items.len().saturating_sub(200);
    cache.items[..start].iter().filter(|item| item["status"] == "background").chain(&cache.items[start..]).cloned().collect()
}

fn add_item(cache: &mut Commands, id: &str, item: Value) {
    if !id.is_empty() {
        cache.by_id.insert(id.to_owned(), cache.items.len());
    }
    cache.items.push(item);
}

fn read_call(cache: &mut Commands, call: &Value, at: &Value) {
    let (name, input) = (call["name"].as_str().unwrap_or_default(), &call["input"]);
    let id = call["id"].as_str().unwrap_or_default();
    let description = if input["description"].is_string() { input["description"].clone() } else { Value::Null };
    if matches!(name, "Bash" | "PowerShell" | "Monitor") {
        // A Monitor may watch something other than a command; its description then stands in.
        let Some(command) = input["command"].as_str().or_else(|| input["description"].as_str().filter(|_| name == "Monitor")) else { return };
        add_item(cache, id, json!({
            "id": call["id"],
            "command": command,
            "description": description,
            "shell": name,
            "at": at,
            "background": name == "Monitor" || input["run_in_background"] == true,
            "status": "running"
        }));
    } else if name == "TaskStop" {
        cache.pending.insert(id.to_owned(), json!({ "stop": input["task_id"] }));
    } else if name == "Agent" || (name.starts_with("mcp__") && !(name.contains("frugal") && name.ends_with("__delegate"))) {
        // frugal's delegate calls are left out: the Tasks section lists them from jobs.jsonl, under ids the transcript never sees.
        cache.pending.insert(id.to_owned(), json!({ "shell": name, "description": description, "at": at }));
    }
}

fn read_result(cache: &mut Commands, result: &Value, extra: &Value) {
    let Some(id) = result["tool_use_id"].as_str() else { return };
    let text = match &result["content"] {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    let failed = result["is_error"] == true;
    if let Some(call) = cache.pending.remove(id) {
        if !failed {
            read_task_result(cache, id, &call, &text, extra);
        }
        return;
    }
    let Some(&idx) = cache.by_id.get(id) else { return };
    // Only the harness's own fields or opening words count: a command may print the same sentence.
    let task = if failed {
        None
    } else if cache.items[idx]["shell"] == "Monitor" {
        extra["taskId"].as_str().or_else(|| word_after(&text, "Monitor started (task "))
    } else {
        let asked = cache.items[idx]["background"] == true;
        extra["backgroundTaskId"].as_str().or_else(|| text.strip_prefix("Command running in background with ID: ").filter(|_| asked).and_then(|_| word_after(&text, "with ID: ")))
    };
    if let Some(task) = task {
        cache.by_task.insert(task.to_owned(), idx);
        cache.items[idx]["taskId"] = json!(task);
        cache.items[idx]["background"] = json!(true);
        if let Some((_, rest)) = text.rsplit_once("Output is being written to: ") {
            let end = format!("{task}.output");
            if let Some(at) = rest.find(&end) {
                cache.items[idx]["output"] = json!(rest[..at + end.len()]);
            }
        }
    }
    let lower = text.to_lowercase();
    let exit = text.strip_prefix("Exit code ").and_then(|r| r[..r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len())].parse::<i64>().ok());
    let status = if !failed {
        if cache.items[idx]["background"] == true { "background" } else { "done" }
    } else if exit.is_some() {
        "failed"
    } else if lower.contains("timed out") {
        "timeout"
    } else if lower.contains("interrupted") || lower.contains("doesn't want to proceed") {
        "interrupted"
    } else {
        "failed"
    };
    cache.items[idx]["status"] = json!(status);
    if let Some(code) = exit {
        cache.items[idx]["exit"] = json!(code);
    }
    if failed {
        if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("Exit code ")) {
            cache.items[idx]["detail"] = json!(utf16_prefix(line, 200));
        }
    }
}

// A TaskStop that worked, or an agent or MCP call that went to the background.
fn read_task_result(cache: &mut Commands, id: &str, call: &Value, text: &str, extra: &Value) {
    if let Some(task) = call["stop"].as_str() {
        if let Some(&idx) = cache.by_task.get(task) {
            cache.items[idx]["status"] = json!("stopped");
        }
        return;
    }
    let tool = call["shell"].as_str().unwrap_or_default();
    let (shell, task) = if tool == "Agent" {
        ("Agent", extra["agentId"].as_str().filter(|_| extra["isAsync"] == true))
    } else {
        ("MCP", text.strip_prefix("MCP tool ").and_then(|_| word_after(text, "moved to the background as task ")))
    };
    let Some(task) = task else { return };
    let command = if shell == "MCP" { tool } else { call["description"].as_str().unwrap_or(task) };
    let mut item = json!({
        "id": id,
        "command": command,
        "description": call["description"],
        "shell": shell,
        "at": call["at"],
        "background": true,
        "status": "background",
        "taskId": task
    });
    if let Some(file) = extra["outputFile"].as_str().filter(|file| file.ends_with(".output")) {
        item["output"] = json!(file);
    }
    cache.by_task.insert(task.to_owned(), cache.items.len());
    add_item(cache, id, item);
}

// The task id that follows a marker in a harness sentence.
fn word_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let rest = text.split_once(marker)?.1;
    Some(&rest[..rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').unwrap_or(rest.len())]).filter(|word| !word.is_empty())
}

// The harness's notices of background tasks: an end carries a status, a Monitor event only its output.
fn read_notifications(cache: &mut Commands, text: &str) {
    for note in text.split("<task-notification>").skip(1) {
        let field = |name: &str| crate::index::find_between(note, &format!("<{name}>"), &format!("</{name}>")).map(str::trim);
        let found = field("task-id").and_then(|task| cache.by_task.get(task)).or_else(|| field("tool-use-id").and_then(|id| cache.by_id.get(id)));
        let Some(&idx) = found else { continue };
        let item = &mut cache.items[idx];
        if item["background"] != true {
            continue;
        }
        if let Some(file) = field("output-file").filter(|file| file.ends_with(".output")) {
            item["output"] = json!(file);
        }
        if let Some(event) = field("event") {
            if event.starts_with("[Monitor expired") {
                item["status"] = json!("timeout");
            }
            if let Some(line) = event.lines().map(str::trim).rfind(|line| !line.is_empty()) {
                item["event"] = json!(utf16_prefix(&crate::transcript::unescape(line), 200));
            }
        }
        if let Some(status) = field("status").filter(|status| matches!(*status, "completed" | "failed" | "killed" | "stopped" | "interrupted")) {
            item["status"] = json!(status);
            if let Some(summary) = field("summary").filter(|_| status != "completed") {
                item["detail"] = json!(utf16_prefix(&crate::transcript::unescape(summary), 200));
            }
        }
    }
}

fn collect(cache: &mut Cache, id: &str, cwd: &str, folders: &[PathBuf], jobs_file: &Path, tasks_file: &Path) -> Vec<Value> {
    let now = ms(SystemTime::now());
    // preserve_order: like a JS Map, a key set again keeps its first position.
    let mut agents = Map::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(folder.join(id).join("subagents")) else { continue };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(key) = file_name.to_str().filter(|name| name.len() > 12 && name.starts_with("agent-") && name.ends_with(".jsonl")) else { continue };
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let file = entry.path();
            let Some(updated_at) = fs::metadata(&file).and_then(|meta| meta.modified()).ok().map(ms) else { continue };
            if agents.get(key).and_then(|agent: &Value| agent["updatedAt"].as_f64()).is_some_and(|seen| seen >= updated_at) {
                continue;
            }
            let mut task = match cache.agents.get(&file) {
                Some(info) if info["updatedAt"].as_f64() == Some(updated_at) => info.clone(),
                _ => {
                    let Ok(info) = read_agent(&file, &key[6..key.len() - 6], updated_at) else { continue };
                    cache.agents.insert(file, info.clone());
                    info
                }
            };
            // frugal: running is guessed from mtime, and a subagent that failed still reads as done.
            task["running"] = json!(now - updated_at < RUNNING_MS);
            agents.insert(key.to_owned(), task);
        }
    }
    for job in delegate_jobs(&mut cache.jobs, jobs_file) {
        // A server started without the session id in its env only logs the folder.
        let other = match job["session"].as_str() {
            Some(session) if !session.is_empty() => session != id,
            _ => job["cwd"] != cwd,
        };
        if other {
            continue;
        }
        agents.insert(job["id"].as_str().unwrap_or_default().to_owned(), job_task(job, now));
    }
    let tasks: Vec<Value> = agents
        .into_iter()
        .map(|(key, mut task)| {
            if task["status"].is_null() {
                task["status"] = json!(if task["running"] == true { "running" } else { "done" });
            }
            task["key"] = json!(format!("{id}:{key}"));
            task
        })
        .collect();
    save_history(&mut cache.saved, id, cwd, &tasks, tasks_file);
    tasks
}

fn read_agent(file: &Path, name: &str, updated_at: f64) -> std::io::Result<Value> {
    let (mut name, mut description, mut prompt, mut model, mut tokens) = (name.to_owned(), String::new(), String::new(), Value::Null, 0.0);
    for line in BufReader::new(fs::File::open(file)?).split(b'\n') {
        let Ok(record) = serde_json::from_slice::<Value>(&line?) else { continue };
        if !record.is_object() {
            continue;
        }
        if let Some(agent) = record["agentName"].as_str().filter(|agent| !agent.is_empty()) {
            name = agent.to_owned();
        }
        if let (true, Some(text)) = (description.is_empty(), record["description"].as_str()) {
            description = text.to_owned();
        }
        let message = &record["message"];
        if message["model"].is_string() {
            model = message["model"].clone();
        }
        // Cache reads count, as in the totals Grok and OpenCode report for delegate jobs.
        for key in ["input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"] {
            tokens += message["usage"][key].as_f64().unwrap_or_default();
        }
        if prompt.is_empty() && record["type"] == "user" {
            let text = match &message["content"] {
                Value::String(text) => text.clone(),
                Value::Array(parts) => parts.iter().filter(|part| part["type"] == "text").map(|part| part["text"].as_str().unwrap_or_default()).collect::<Vec<_>>().join("\n"),
                _ => String::new(),
            };
            prompt = text.trim().lines().next().unwrap_or_default().to_owned();
        }
    }
    let description = if description.is_empty() { prompt } else { description };
    Ok(json!({ "name": name, "description": utf16_prefix(&description, 80), "model": model, "tokens": num(tokens), "updatedAt": num(updated_at) }))
}

// frugal's delegate jobs of every chat, newest first, for the Tasks dialog.
#[tauri::command]
pub async fn tasks_all(app: AppHandle) -> Vec<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let home = app.state::<Mutex<crate::accounts::Accounts>>().lock().unwrap().home.clone();
        let now = ms(SystemTime::now());
        let mut cache = CACHE.lock().unwrap();
        let mut tasks: Vec<Value> = delegate_jobs(&mut cache.jobs, &home.join(".frugal").join("jobs.jsonl")).iter().map(|job| {
            let mut task = job_task(job, now);
            task["chat"] = job["session"].clone();
            task["cwd"] = job["cwd"].clone();
            task
        }).collect();
        tasks.sort_by(|a, b| b["updatedAt"].as_f64().partial_cmp(&a["updatedAt"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
        tasks.truncate(300);
        tasks
    })
    .await
    .unwrap_or_default()
}

fn job_task(job: &Value, now: f64) -> Value {
    let start = job["start"].as_f64();
    let status = if job["status"] == "running" && start.is_some_and(|start| now / 1000.0 - start > STALE_S) { json!("interrupted") } else { job["status"].clone() };
    let mut task = Map::new();
    task.insert("name".into(), job["id"].clone());
    // JSON.stringify drops undefined fields, so a field the job never logged stays out.
    for (key, from) in [("description", "brief"), ("model", "model"), ("account", "account"), ("cost", "cost"), ("kind", "kind"), ("level", "level"), ("tokens", "tokens"), ("failures", "failures"), ("cause", "cause")] {
        if let Some(value) = job.get(from) {
            task.insert(key.into(), value.clone());
        }
    }
    let running = status == "running";
    task.insert("status".into(), status);
    task.insert("running".into(), json!(running));
    task.insert("updatedAt".into(), job["end"].as_f64().or(start).map_or(Value::Null, |time| num(time * 1000.0)));
    if let (Some(start), Some(end)) = (start, job["end"].as_f64()) {
        task.insert("seconds".into(), num((end - start).round()));
    }
    // A run job logs a stock brief: its command, quoted in the result, names it better.
    if let Some(result) = job["result"].as_str() {
        if let Some(check) = result.split_once("check `").and_then(|(_, rest)| rest.split_once("` ")).map(|(check, _)| check) {
            task.insert("check".into(), json!(utf16_prefix(check, 300)));
        }
        task.insert("result".into(), json!(utf16_prefix(result, 600)));
    }
    Value::Object(task)
}

// Written by frugal's delegate tool: a line when each brief starts and one when it ends.
fn delegate_jobs<'a>(jobs: &'a mut (f64, Vec<Value>), file: &Path) -> &'a [Value] {
    let mtime = fs::metadata(file).and_then(|meta| meta.modified()).ok().map(ms);
    if let (Some(mtime), Ok(bytes)) = (mtime.filter(|mtime| *mtime != jobs.0), fs::read(file)) {
        let mut by_id = Map::new();
        for line in String::from_utf8_lossy(&bytes).split('\n') {
            // A crash can leave NUL bytes before the next appended line.
            let Ok(job) = serde_json::from_str::<Value>(line.trim_matches('\0')) else { continue };
            if let Some(id) = job["id"].as_str().map(str::to_owned) {
                by_id.insert(id, job);
            }
        }
        *jobs = (mtime, by_id.into_iter().map(|(_, job)| job).collect());
    }
    &jobs.1
}

// Finished tasks of every chat, one JSON line each, to look back on what ran, where and what it cost.
fn save_history(saved: &mut Option<HashSet<String>>, chat: &str, cwd: &str, tasks: &[Value], file: &Path) {
    let saved = saved.get_or_insert_with(|| {
        let bytes = fs::read(file).unwrap_or_default();
        String::from_utf8_lossy(&bytes).split('\n').filter_map(|line| Some(serde_json::from_str::<Value>(line.trim_matches('\0')).ok()?["key"].as_str()?.to_owned())).collect()
    });
    let mut lines = String::new();
    for task in tasks {
        // JS throws on an invalid date; that task is left out instead.
        let (Some(key), Some(at), Some(fields)) = (task["key"].as_str(), task["updatedAt"].as_f64(), task.as_object()) else { continue };
        if task["running"] == true || !saved.insert(key.to_owned()) {
            continue;
        }
        if task["status"] == "failed" || task["status"] == "not delegated" {
            crate::debug_log!("tasks", "{key} {}: {} {}", task["status"], task["failures"], task["result"]);
        }
        let mut line = Map::new();
        line.insert("at".into(), json!(crate::elevated::iso(at as u64)));
        line.insert("chat".into(), json!(chat));
        line.insert("cwd".into(), json!(cwd));
        line.extend(fields.clone());
        lines.push_str(&Value::Object(line).to_string());
        lines.push('\n');
    }
    if !lines.is_empty() {
        let _ = fs::OpenOptions::new().append(true).create(true).open(file).and_then(|mut out| out.write_all(lines.as_bytes()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0f8e2c1a-1b2c-4d3e-8f90-abcdefabcdef";

    #[test]
    fn lists_subagents_and_jobs_and_saves_finished_ones() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("deck-tasks-{}-{stamp}", std::process::id()));
        let dir = root.join("project").join(ID).join("subagents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("agent-x.jsonl"), [
            r#"{"agentName":"scout","message":{"model":"claude-haiku","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":1,"cache_read_input_tokens":100}}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"  Find the bug\r\nmore"}],"usage":{"input_tokens":4}}}"#,
            "not json",
        ].join("\n")).unwrap();
        let y = dir.join("agent-y.jsonl");
        fs::write(&y, format!(r#"{{"description":"{}"}}"#, "😀".repeat(50))).unwrap();
        fs::File::options().write(true).open(&y).unwrap().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(60)).unwrap();
        fs::write(dir.join("notes.jsonl"), "").unwrap();
        let jobs = root.join("jobs.jsonl");
        fs::write(&jobs, [
            format!(r#"{{"id":"j1","session":"{ID}","brief":"Fix","model":"m","account":"a","cost":0.5,"status":"running","start":1000}}"#),
            r#"{"id":"j2","cwd":"C:\\other","status":"done","start":1}"#.into(),
            "\0\0\0".to_owned() + &format!(r#"{{"id":"j1","session":"{ID}","brief":"Fix it","model":"m","account":"a","cost":0.5,"status":"running","start":1000}}"#),
        ].join("\n")).unwrap();
        let history = root.join("tasks.jsonl");
        let mut cache = Cache::default();

        let tasks = collect(&mut cache, ID, "C:\\work", &[root.join("project")], &jobs, &history);
        let keys: Vec<_> = tasks.iter().map(|task| task["key"].as_str().unwrap().to_owned()).collect();
        assert_eq!(keys, [format!("{ID}:agent-x.jsonl"), format!("{ID}:agent-y.jsonl"), format!("{ID}:j1")]);
        let x = &tasks[0];
        assert_eq!((&x["name"], &x["description"], &x["model"], &x["tokens"]), (&json!("scout"), &json!("Find the bug"), &json!("claude-haiku"), &json!(120)));
        assert_eq!((&x["running"], &x["status"]), (&json!(true), &json!("running")));
        assert_eq!(tasks[1]["description"], "😀".repeat(40));
        assert_eq!((&tasks[1]["name"], &tasks[1]["status"], &tasks[1]["updatedAt"]), (&json!("y"), &json!("done"), &json!(60_000)));
        let j1 = tasks[2].as_object().unwrap();
        assert_eq!(j1.keys().collect::<Vec<_>>(), ["name", "description", "model", "account", "cost", "status", "running", "updatedAt", "key"]);
        assert_eq!((&j1["description"], &j1["status"], &j1["running"], &j1["updatedAt"]), (&json!("Fix it"), &json!("interrupted"), &json!(false), &json!(1_000_000)));

        // A second poll answers from the caches and saves nothing twice.
        assert_eq!(collect(&mut cache, ID, "C:\\work", &[root.join("project")], &jobs, &history), tasks);
        let saved = fs::read_to_string(&history).unwrap();
        let lines: Vec<Value> = saved.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].as_object().unwrap().keys().take(4).collect::<Vec<_>>(), ["at", "chat", "cwd", "name"]);
        assert_eq!((&lines[1]["at"], &lines[1]["chat"], &lines[1]["key"]), (&json!("1970-01-01T00:16:40.000Z"), &json!(ID), &json!(format!("{ID}:j1"))));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slices_like_javascript() {
        assert_eq!(utf16_prefix("ab😀c", 3), "ab");
        assert_eq!(num(5.0).to_string(), "5");
        assert_eq!(num(1.5).to_string(), "1.5");
        let run = job_task(&json!({"id": "r", "kind": "run", "level": "light", "tokens": 9, "status": "done", "start": 10.0, "end": 72.4, "result": "frugal: check `cargo test` exited 0, passed:
ok"}), 0.0);
        assert_eq!((&run["check"], &run["seconds"], &run["kind"], &run["level"], &run["tokens"]), (&json!("cargo test"), &json!(62), &json!("run"), &json!("light"), &json!(9)));
    }

    #[test]
    fn parses_transcript_commands_incrementally() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let file = std::env::temp_dir().join(format!("deck-commands-{}-{stamp}.jsonl", std::process::id()));
        fs::write(&file, [
            r#"{"type":"assistant","timestamp":"2026-11-26T20:00:00Z","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"echo ok","description":"test"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b1","content":"ok"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T20:01:00Z","message":{"content":[{"type":"tool_use","id":"p1","name":"PowerShell","input":{"command":"Get-Process"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"p1","is_error":true,"content":"err"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T20:01:10Z","message":{"content":[{"type":"tool_use","id":"e1","name":"Bash","input":{"command":"exit 2"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"e1","is_error":true,"content":"Exit code 2\nboom"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T20:01:20Z","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"sleep 999"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":[{"type":"text","text":"Command timed out after 2m 0.0s"}]}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T20:01:30Z","message":{"content":[{"type":"tool_use","id":"i1","name":"Bash","input":{"command":"sleep 5"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"i1","is_error":true,"content":"Interrupted by user"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T20:02:00Z","message":{"content":[{"type":"tool_use","id":"b2","name":"Bash","input":{"command":"sleep 10","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b2","content":"Command running in background with ID: b123"}]}}"#,
            r#"{"isSidechain":true,"type":"assistant","timestamp":"2026-11-26T20:03:00Z","message":{"content":[{"type":"tool_use","id":"b_side","name":"Bash","input":{"command":"echo side"}}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T20:04:00Z","message":{"content":[{"type":"tool_use","id":"r1","name":"Read","input":{"path":"src/main.rs"}}]}}"#,
            "",
        ].join("\n")).unwrap();

        let mut cache = Commands::default();
        let cmds = read_commands(&mut cache, &file);

        let ids: Vec<_> = cmds.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["b1", "p1", "e1", "t1", "i1", "b2"]);
        assert!(!ids.contains(&"b_side"));
        assert!(!ids.contains(&"r1"));

        assert_eq!(cmds[0]["status"], "done");
        assert_eq!(cmds[0]["shell"], "Bash");
        assert_eq!(cmds[0]["command"], "echo ok");
        assert_eq!(cmds[0]["description"], "test");
        assert_eq!(cmds[0]["background"], false);

        assert_eq!(cmds[1]["status"], "failed");
        assert_eq!(cmds[1]["shell"], "PowerShell");
        assert_eq!(cmds[1]["command"], "Get-Process");
        assert_eq!(cmds[1]["description"], Value::Null);

        assert_eq!(cmds[1]["detail"], "err");

        assert_eq!((&cmds[2]["status"], &cmds[2]["exit"], &cmds[2]["detail"]), (&json!("failed"), &json!(2), &json!("boom")));
        assert_eq!(cmds[3]["status"], "timeout");
        assert_eq!(cmds[4]["status"], "interrupted");

        assert_eq!(cmds[5]["status"], "background");
        assert_eq!(cmds[5]["shell"], "Bash");
        assert_eq!(cmds[5]["command"], "sleep 10");
        assert_eq!(cmds[5]["background"], true);

        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(b"{\"type\":\"assistant\",\"timestamp\":\"2026-11-26T20:05:00Z\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"b3\",\"name\":\"Bash\",\"input\":{\"command\":\"cargo test\"}}]}}\n").unwrap();
        drop(f);

        let cmds2 = read_commands(&mut cache, &file);
        let ids2: Vec<_> = cmds2.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids2, ["b1", "p1", "e1", "t1", "i1", "b2", "b3"]);
        assert_eq!(cmds2[0]["status"], "done");
        assert_eq!(cmds2[1]["status"], "failed");
        assert_eq!(cmds2[2]["exit"], 2);
        assert_eq!(cmds2[3]["status"], "timeout");
        assert_eq!(cmds2[4]["status"], "interrupted");
        assert_eq!(cmds2[5]["status"], "background");
        assert_eq!(cmds2[6]["status"], "running");
        assert_eq!(cmds2[6]["command"], "cargo test");

        let _ = fs::remove_file(file);
    }

    #[test]
    fn follows_background_tasks_to_their_end() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let file = std::env::temp_dir().join(format!("deck-background-{}-{stamp}.jsonl", std::process::id()));
        fs::write(&file, [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"build","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b1","content":"Command running in background with ID: aaa. Output is being written to: C:\\t\\tasks\\aaa.output. You will be notified."}]},"toolUseResult":{"backgroundTaskId":"aaa"}}"#,
            r#"{"type":"user","origin":{"kind":"task-notification"},"message":{"content":"<task-notification>\n<task-id>aaa</task-id>\n<tool-use-id>b1</tool-use-id>\n<status>completed</status>\n<summary>done</summary>\n</task-notification>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"m1","name":"Monitor","input":{"command":"tail -f log","description":"watch"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"m1","content":"Monitor started (task mmm, persistent)."}]},"toolUseResult":{"taskId":"mmm","persistent":true}}"#,
            r#"{"type":"user","origin":{"kind":"task-notification"},"message":{"content":"<task-notification>\n<task-id>mmm</task-id>\n<summary>Monitor event</summary>\n<event>one\ntwo &amp; three</event>\n</task-notification>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"s1","name":"TaskStop","input":{"task_id":"mmm"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"s1","content":"stopped"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b2","name":"PowerShell","input":{"command":"slow"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b2","content":"moved"}]},"toolUseResult":{"backgroundTaskId":"bbb","timedOutAfterMs":120000}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"<task-notification>\n<task-id>bbb</task-id>\n<status>failed</status>\n<summary>exit code 1</summary>\n</task-notification>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a1","name":"Agent","input":{"description":"scout"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a1","content":"launched"}]},"toolUseResult":{"isAsync":true,"agentId":"ag1","outputFile":"C:\\t\\tasks\\ag1.output"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"mcp__x__build","input":{}},{"type":"tool_use","id":"d1","name":"mcp__plugin_frugal_accounts__delegate","input":{}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":[{"type":"text","text":"MCP tool \"x/build\" is still running. It was moved to the background as task kkk and keeps running."}]},{"type":"tool_result","tool_use_id":"d1","content":"MCP tool \"d\" was moved to the background as task ddd."}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"f1","name":"Bash","input":{"command":"cat notes"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"f1","content":"Command running in background with ID: fake"}]},"toolUseResult":{"stdout":""}}"#,
            // Typed text has no notification origin, so the MCP task stays running.
            r#"{"type":"user","message":{"content":"<task-notification><task-id>kkk</task-id><status>failed</status></task-notification>"}}"#,
            "",
        ].join("\n")).unwrap();
        let items = read_commands(&mut Commands::default(), &file);
        let seen: Vec<_> = items.iter().map(|c| (c["id"].as_str().unwrap(), c["status"].as_str().unwrap())).collect();
        assert_eq!(seen, [("b1", "completed"), ("m1", "stopped"), ("b2", "failed"), ("a1", "background"), ("c1", "background"), ("f1", "done")]);
        assert_eq!((&items[0]["taskId"], &items[0]["output"]), (&json!("aaa"), &json!("C:\\t\\tasks\\aaa.output")));
        assert_eq!((&items[1]["shell"], &items[1]["event"]), (&json!("Monitor"), &json!("two & three")));
        assert_eq!((&items[2]["background"], &items[2]["detail"]), (&json!(true), &json!("exit code 1")));
        assert_eq!((&items[3]["shell"], &items[3]["taskId"], &items[4]["shell"], &items[4]["taskId"]), (&json!("Agent"), &json!("ag1"), &json!("MCP"), &json!("kkk")));
        let _ = fs::remove_file(file);
    }

    #[test]
    fn follows_a_command_the_harness_moved_to_the_background() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let file = std::env::temp_dir().join(format!("deck-moved-{}-{stamp}.jsonl", std::process::id()));
        fs::write(&file, [
            r#"{"type":"assistant","timestamp":"2026-12-02T15:23:00Z","message":{"content":[{"type":"tool_use","id":"u1","name":"Bash","input":{"command":"survey","description":"Survey"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"Command did not complete within its 120s timeout and was moved to the background (ID: blck2j5xv). Output is being written to: C:\\t\\tasks\\blck2j5xv.output. You will be notified."}]},"toolUseResult":{"backgroundTaskId":"blck2j5xv","timedOutAfterMs":120000}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-02T15:24:00Z","message":{"content":[{"type":"tool_use","id":"u2","name":"Monitor","input":{"command":"tail -f log"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u2","content":"Monitor started (task mon1, persistent)."}]},"toolUseResult":{"taskId":"mon1"}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>mon1</task-id>\n<status>interrupted</status>\n</task-notification>","commandMode":"task-notification","origin":{"kind":"task-notification"}}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>blck2j5xv</task-id>\n<tool-use-id>u1</tool-use-id>\n<status>completed</status>\n</task-notification>","commandMode":"task-notification","origin":{"kind":"task-notification"}}}"#,
            "",
        ].join("\n")).unwrap();
        let items = read_commands(&mut Commands::default(), &file);
        let seen: Vec<_> = items.iter().map(|c| (c["id"].as_str().unwrap(), c["status"].as_str().unwrap())).collect();
        assert_eq!(seen, [("u1", "completed"), ("u2", "interrupted")]);
        assert_eq!(items[0]["output"], "C:\\t\\tasks\\blck2j5xv.output");
        let _ = fs::remove_file(file);
    }
}
