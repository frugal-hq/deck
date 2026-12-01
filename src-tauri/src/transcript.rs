// A session's transcript as readable messages, and the sessions a chat went through before it: the history shown
// above a resumed chat in same-tab mode. Reads the same files index.rs indexes, archive copies included.

use flate2::read::GzDecoder;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use crate::{archive, index};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// The input that says most about a tool call, first match wins; a path shows as its file name.
const TOOL_ARGS: [&str; 8] = ["file_path", "path", "notebook_path", "command", "pattern", "url", "query", "description"];
// Blocks the harness and the hooks add around what the person typed.
const NOISE: [&str; 5] = ["system-reminder", "user-prompt-submit-hook", "local-command-caveat", "local-command-stdout", "local-command-stderr"];
const TOOL_LINE: usize = 80;

fn short(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max { line } else { format!("{}…", line.chars().take(max).collect::<String>()) }
}

fn tool_line(block: &Value) -> String {
    let name = block["name"].as_str().unwrap_or("Tool");
    let found = TOOL_ARGS.iter().find_map(|key| block["input"][*key].as_str().filter(|arg| !arg.trim().is_empty()).map(|arg| (*key, arg)));
    match found {
        Some((key, arg)) if key.ends_with("path") => format!("{name} {}", arg.rsplit(['/', '\\']).next().unwrap_or(arg)),
        Some((_, arg)) => format!("{name}: {}", short(arg, TOOL_LINE)),
        None => name.to_owned(),
    }
}

fn user_text(text: &str) -> String {
    if let Some(name) = index::find_between(text, "<command-name>", "</command-name>") {
        let args = index::find_between(text, "<command-args>", "</command-args>").unwrap_or("");
        return index::trim(&format!("{name} {args}")).to_owned();
    }
    let mut text = text.to_owned();
    for tag in NOISE {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        while let Some(start) = text.find(&open) {
            match text[start..].find(&close) {
                Some(end) => text.replace_range(start..start + end + close.len(), ""),
                None => text.truncate(start),
            }
        }
    }
    index::trim(&text).to_owned()
}

// One message per text block and one line per tool call; thinking, tool results, sidechains and meta lines are left out.
fn record_messages(record: &Value, model: &mut Option<String>, out: &mut Vec<Value>) {
    let role = match record["type"].as_str() { Some("user") => "user", Some("assistant") => "assistant", _ => return };
    if ["isSidechain", "isMeta", "toolUseResult", "isCompactSummary"].iter().any(|key| index::truthy(&record[*key])) { return; }
    if record["message"]["model"] == "<synthetic>" { return; }
    if role == "assistant" && model.is_none() { *model = record["message"]["model"].as_str().map(str::to_owned); }
    let mut add = |role: &str, text: String| {
        if !text.is_empty() { out.push(json!({"role": role, "text": text, "time": record["timestamp"], "uuid": record["uuid"]})); }
    };
    let text_of = |text: &str| if role == "user" { user_text(text) } else { index::trim(text).to_owned() };
    match &record["message"]["content"] {
        Value::String(text) => add(role, text_of(text)),
        Value::Array(blocks) => for block in blocks {
            match block["type"].as_str() {
                Some("text") => add(role, text_of(block["text"].as_str().unwrap_or_default())),
                Some("tool_use") if role == "assistant" => add("tool", tool_line(block)),
                _ => {}
            }
        },
        _ => {}
    }
}

// Reads up to `limit` messages; the model is the first one an assistant line names.
fn read_transcript(reader: impl Read, limit: usize) -> (Vec<Value>, Option<String>) {
    let mut messages = Vec::new();
    let mut model = None;
    for line in BufReader::new(reader).split(b'\n').map_while(|line| line.ok()) {
        if messages.len() >= limit { break; }
        if let Ok(record) = serde_json::from_slice::<Value>(&line) { record_messages(&record, &mut model, &mut messages); }
    }
    messages.truncate(limit);
    (messages, model)
}

fn load(id: &str, limit: usize) -> Result<Value> {
    let file: Option<String> = index::open_read()?.query_row("SELECT file FROM sessions WHERE id = ?", [id], |row| row.get(0)).optional()?;
    let missing = || crate::i18n::t("error.transcript-missing", &[]);
    let file = PathBuf::from(file.ok_or_else(missing)?);
    let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?);
    // Claude Code may have deleted the transcript since the index read it; its archive copy still holds it.
    let path = if file.exists() { file } else { archive::copy_path(&home, &file).filter(|copy| copy.exists()).ok_or_else(missing)? };
    let archived = archive::is_copy(&path.to_string_lossy());
    let source = File::open(&path)?;
    let (messages, model) = if archived { read_transcript(GzDecoder::new(source), limit) } else { read_transcript(source, limit) };
    Ok(json!({"path": path.to_string_lossy(), "archived": archived, "model": model, "messages": messages}))
}

// The session's messages, with the path of the file they came from. A limit of 1 reads only the opening prompt.
#[tauri::command]
pub async fn session_transcript(id: String, limit: Option<usize>) -> std::result::Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || load(&id, limit.unwrap_or(usize::MAX)).map_err(|e| e.to_string()))
        .await.map_err(|e| e.to_string())?
}

// The sessions before this one, oldest first, by the same links the sidebar joins chats with.
fn ancestors<E>(id: &str, mut parent_of: impl FnMut(&str) -> std::result::Result<Option<String>, E>) -> std::result::Result<Vec<String>, E> {
    let mut seen = HashSet::from([id.to_owned()]);
    let mut chain = Vec::new();
    let mut at = id;
    while let Some(parent) = parent_of(at)?.filter(|parent| seen.insert(parent.clone())) {
        chain.push(parent);
        at = chain.last().unwrap();
    }
    chain.reverse();
    Ok(chain)
}

#[tauri::command]
pub async fn sessions_chain(id: String) -> std::result::Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        index::open_read().and_then(|db| {
            let tx = db.unchecked_transaction()?;
            ancestors(&id, |at| index::session_parent(&tx, at))
        }).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const TRANSCRIPT: &str = r#"
{"type":"user","uuid":"u1","timestamp":"2026-01-01T10:00:00Z","message":{"role":"user","content":"Fix the <b>login</b> page\n<system-reminder>hook noise</system-reminder>"}}
{"type":"attachment","uuid":"a0","attachment":{"type":"hook_success"}}
{"type":"assistant","uuid":"a1","timestamp":"2026-01-01T10:00:01Z","message":{"model":"claude-opus-4","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Reading it first."},{"type":"tool_use","name":"Edit","input":{"file_path":"C:\\app\\src\\app.js","old_string":"a"}}]}}
{"type":"user","uuid":"u2","toolUseResult":{"stdout":"x"},"message":{"content":[{"type":"tool_result","content":"edited"}]}}
{"type":"user","uuid":"u3","message":{"content":[{"type":"tool_result","content":"no marker"}]}}
{"type":"assistant","uuid":"a2","timestamp":"2026-01-01T10:00:02Z","message":{"model":"claude-opus-4","content":[{"type":"tool_use","name":"Bash","input":{"command":"git   push\norigin main"}}]}}
{"type":"user","uuid":"u4","isMeta":true,"message":{"content":"skill text"}}
{"type":"assistant","uuid":"a3","isSidechain":true,"message":{"content":[{"type":"text","text":"subagent"}]}}
{"type":"assistant","uuid":"a4","message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}]}}
{"type":"user","uuid":"u5","message":{"content":"<system-reminder>only noise</system-reminder>"}}
{"type":"user","uuid":"u6","message":{"content":"<command-message>frugal</command-message><command-name>/frugal</command-name><command-args>Goal: ship it</command-args>"}}
not json
{"type":"assistant","uuid":"a5","message":{"content":[{"type":"text","text":"Done."},{"type":"tool_use","name":"Task","input":{}}]}}
"#;

    #[test]
    fn transcript_keeps_the_conversation_and_collapses_tools() {
        let (messages, model) = read_transcript(TRANSCRIPT.as_bytes(), usize::MAX);
        let rows: Vec<_> = messages.iter().map(|m| (m["role"].as_str().unwrap(), m["text"].as_str().unwrap(), m["uuid"].as_str().unwrap())).collect();
        assert_eq!(rows, vec![
            ("user", "Fix the <b>login</b> page", "u1"),
            ("assistant", "Reading it first.", "a1"),
            ("tool", "Edit app.js", "a1"),
            ("tool", "Bash: git push origin main", "a2"),
            ("user", "/frugal Goal: ship it", "u6"),
            ("assistant", "Done.", "a5"),
            ("tool", "Task", "a5"),
        ]);
        assert_eq!(messages[0]["time"], "2026-01-01T10:00:00Z");
        assert_eq!(model.as_deref(), Some("claude-opus-4"));
        let (first, _) = read_transcript(TRANSCRIPT.as_bytes(), 1);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["uuid"], "u1");
    }

    #[test]
    fn transcript_chain_runs_oldest_first_and_stops_on_a_loop() {
        let parents: HashMap<String, String> = [("c", "b"), ("b", "a"), ("a", "c"), ("x", "y")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let chain = |id| ancestors(id, |at| Ok::<_, ()>(parents.get(at).cloned())).unwrap();
        assert_eq!(chain("c"), vec!["a", "b"]);
        assert_eq!(chain("y"), Vec::<String>::new());
        assert_eq!(chain("x"), vec!["y"]);
    }
}
