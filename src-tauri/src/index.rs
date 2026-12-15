#![allow(dead_code)] // The organizer's writes (titles, model joins and workspaces) come with phase 4.

use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{named_params, params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use notify::{RecursiveMode, Watcher};
use tauri::{AppHandle, Emitter, Manager, State};
use crate::chat::Chats;
use crate::handoff;
use crate::archive;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CHUNK: usize = 1 << 20;
const BATCH: usize = 500;

fn text(value: &Value) -> Value {
    value.as_str().map_or(Value::Null, |s| json!(s))
}

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub(crate) fn whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

pub(crate) fn trim(s: &str) -> &str {
    s.trim_matches(whitespace)
}

fn collapse_ws(s: &str) -> String {
    s.split(whitespace).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

fn first_text(content: &Value) -> &Value {
    if content.is_string() { content } else {
        content.as_array().and_then(|a| a.iter().find(|b| b["type"] == "text"))
            .map_or(&Value::Null, |b| &b["text"])
    }
}

fn line_end(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}')
}

fn goal_line(prompt: &str) -> Option<&str> {
    for (start, _) in std::iter::once((0, '\n')).chain(
        prompt.char_indices().filter(|(_, c)| line_end(*c)).map(|(i, c)| (i + c.len_utf8(), c))
    ) {
        if let Some(rest) = prompt[start..].strip_prefix("Goal:") {
            let tail = rest.trim_start_matches(whitespace);
            if let Some(line) = tail.split(line_end).next().filter(|s| !s.is_empty()) { return Some(line); }
            // JS \s* backtracks when the only possible .+ capture is whitespace.
            if let Some((i, _)) = rest.char_indices().rev().find(|(_, c)| !line_end(*c)) {
                return rest[i..].split(line_end).next();
            }
        }
    }
    None
}

pub(crate) fn find_between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let rest = &s[s.find(open)? + open.len()..];
    Some(&rest[..rest.find(close)?])
}

fn strip_tags(mut s: &str) -> String {
    let mut out = String::new();
    while let Some(start) = s.find('<') {
        out.push_str(&s[..start]);
        s = &s[start..];
        if let Some(end) = s[1..].find('>').map(|i| i + 1).filter(|&i| i > 1) {
            out.push(' ');
            s = &s[end + 1..];
        } else {
            out.push('<');
            s = &s[1..];
        }
    }
    out + s
}

fn prompt_title(content: &Value) -> Option<String> {
    let prompt = first_text(content).as_str()?;
    let command = prompt.match_indices("<command-name>").find_map(|(i, _)| {
        find_between(&prompt[i..], "<command-name>", "</command-name>").filter(|s| !s.contains(line_end))
    });
    let args = find_between(prompt, "<command-args>", "</command-args>").unwrap_or("");
    let title = if let Some(goal) = goal_line(prompt) { goal.to_owned() }
        else if let Some(command) = command.filter(|s| !s.is_empty()) { format!("{command} {args}") }
        else { strip_tags(prompt) };
    let title = collapse_ws(&title);
    if title.is_empty() { None } else {
        // Rust strings replace the lone surrogate if JS's 120-unit slice splits a pair.
        Some(String::from_utf16_lossy(&title.encode_utf16().take(120).collect::<Vec<_>>()))
    }
}

#[derive(Debug, PartialEq)]
struct HandoffBlock { hash: String, goal: String }

fn starts(line: &str, prefix: &str) -> bool {
    line.trim_start_matches(whitespace).starts_with(prefix)
}

// "Done:" or a note before the colon, as in "Done (uncommitted):".
fn label(line: &str, name: &str) -> bool {
    line.trim_start_matches(whitespace).strip_prefix(name).map(|rest| rest.trim_start_matches(whitespace))
        .is_some_and(|rest| rest.starts_with(':') || (rest.starts_with('(') && rest.contains("):")))
}

fn handoff_block(body: &Value) -> Option<HandoffBlock> {
    let body = body.as_str()?;
    let cut = ["</pasted_content", "</command-args"].iter().filter_map(|s| body.find(s)).min().unwrap_or(body.len());
    let lines: Vec<_> = body[..cut].split('\n').collect();
    let from = lines.iter().position(|s| starts(s, "Goal:"))?;
    let taken = &lines[from..];
    let taken = &taken[..taken.iter().skip(1).position(|s| starts(s, "```")).map_or(taken.len(), |i| i + 1)];
    if !taken.iter().any(|s| label(s, "Done")) || !taken.iter().any(|s| label(s, "Pending")) { return None; }
    let kept: Vec<_> = taken.iter().filter(|s| !starts(s, "Usage:")).map(|s| collapse_ws(s)).filter(|s| !s.is_empty()).collect();
    Some(HandoffBlock { hash: sha1_hex(kept.join("\n").as_bytes()), goal: trim(&kept[0][5..]).to_owned() })
}

fn next_block(body: &Value) -> Option<String> {
    let lines: Vec<_> = body.as_str()?.split('\n').collect();
    let from = lines.iter().rposition(|s| s.trim_start_matches(whitespace).strip_prefix("/frugal")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')))?;
    let taken = &lines[from..];
    let taken = &taken[..taken.iter().position(|s| starts(s, "```")).unwrap_or(taken.len())];
    if !taken.iter().any(|s| starts(s, "Goal:")) || !taken.iter().any(|s| starts(s, "Next step:")) { return None; }
    Some(trim(&taken.iter().filter(|s| !starts(s, "Usage:")).map(|s| s.trim_end_matches(whitespace)).collect::<Vec<_>>().join("\n")).to_owned())
}

#[derive(Debug, PartialEq)]
struct PickOrigin { parent: Option<String>, candidates: Vec<String> }

fn pick_origin(id: &str, hash: &Value, goal: &Value, at: &str, emissions: &[Value]) -> PickOrigin {
    let earlier: Vec<_> = emissions.iter().filter(|r| r["session_id"] != id && r["at"].as_str().is_some_and(|t| t < at)).collect();
    let exact: Vec<_> = earlier.iter().copied().filter(|r| &r["hash"] == hash).collect();
    let pool = if exact.is_empty() { earlier.into_iter().filter(|r| &r["goal"] == goal).collect() } else { exact };
    let latest = pool.iter().filter_map(|r| r["at"].as_str()).max();
    let mut top = Vec::new();
    for row in pool.iter().filter(|r| r["at"].as_str() == latest) {
        let id = row["session_id"].as_str().unwrap().to_owned();
        if !top.contains(&id) { top.push(id); }
    }
    if top.len() == 1 { PickOrigin { parent: top.pop(), candidates: vec![] } }
    else { PickOrigin { parent: None, candidates: top } }
}

// Older Frugal handoffs can use dated section labels, and do not carry a session ID.
fn handoff_quote<'a>(body: &'a str, first_prompt: bool) -> Option<String> {
    let body = trim(body);
    let body = body.strip_prefix("<pasted_content>").map(trim).unwrap_or(body);
    // The plugin skill resolves "/frugal" to "frugal:frugal".
    let strip = |body: &'a str, wrap: &dyn Fn(&str) -> String| ["frugal:frugal", "frugal"].iter()
        .find_map(|name| body.strip_prefix(wrap(name).as_str())).map(trim).unwrap_or(body);
    let body = strip(body, &|name| format!("<command-message>{name}</command-message>"));
    let body = strip(body, &|name| format!("<command-name>/{name}</command-name>"));
    let body = body.strip_prefix("<command-args>").map(trim).unwrap_or(body);
    let body = ["/frugal:frugal", "/frugal"].iter().find_map(|command| body.strip_prefix(command).filter(|rest| rest.starts_with(line_end)))
        .map(trim).unwrap_or(body);
    if first_prompt && !body.starts_with("Goal:") { return None; }
    let end = ["</pasted_content", "</command-args"].iter().filter_map(|tag| body.find(tag)).min().unwrap_or(body.len());
    let mut lines = body[..end].lines().skip_while(|line| !starts(line, "Goal:"));
    let goal = lines.next()?;
    if trim(goal.trim_start().strip_prefix("Goal:")?).is_empty() { return None; }
    let mut fields = 0;
    let mut quote = vec![collapse_ws(goal)];
    for line in lines {
        if starts(line, "```") || starts(line, "Usage:") || starts(line, "User note:") { break; }
        if fields < 2 && starts(line, ["Done", "Pending"][fields])
            && line.trim_start().strip_prefix(["Done", "Pending"][fields]).is_some_and(|rest| {
                rest.starts_with(':') || (rest.starts_with([' ', '(']) && rest.contains(':'))
            })
        { fields += 1; }
        else if fields == 2 && starts(line, "Next step:") { fields += 1; }
        let line = collapse_ws(line);
        if !line.is_empty() { quote.push(line); }
    }
    (fields == 3).then(|| format!("quote:{}", sha1_hex(quote.join("\n").as_bytes())))
}

fn context_tokens(usage: &Value) -> Value {
    let sum = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter()
        .filter_map(|k| usage[k].as_f64()).filter(|n| n.is_finite()).fold(0.0, |sum, n| sum + n);
    if sum.fract() == 0.0 && sum >= i64::MIN as f64 && sum < i64::MAX as f64 { json!(sum as i64) } else { json!(sum) }
}

fn sha1_hex(data: &[u8]) -> String {
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (word, bytes) in w.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 { w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1); }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | ((!b) & d), 0x5a827999),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (value, add) in h.iter_mut().zip([a, b, c, d, e]) { *value = value.wrapping_add(add); }
    }
    h.iter().map(|n| format!("{n:08x}")).collect()
}

fn all(db: &Connection, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(sql)?;
    let names: Vec<_> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let rows = stmt.query_map(params, |row| {
        let mut object = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(n) => json!(n),
                rusqlite::types::ValueRef::Real(n) => json!(n),
                _ => json!(row.get::<_, String>(i)?),
            };
            object.insert(name.clone(), value);
        }
        Ok(Value::Object(object))
    })?;
    rows.collect()
}

pub fn open_index(file: &str) -> Result<Connection> {
    if let Some(parent) = Path::new(file).parent().filter(|p| !p.as_os_str().is_empty()) { fs::create_dir_all(parent)?; }
    let mut db = Connection::open(file)?;
    // Another instance may hold deck.db: rusqlite already waits 5 s for its lock; WAL lets readers run beside a writer.
    db.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0))?;
    if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? >= 7 { return Ok(db); }
    let schema = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = schema.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?;
    if version >= 7 {
        schema.commit()?;
        return Ok(db);
    }
    // Version 3 added session_text, so every transcript is read again to fill it.
    if version < 3 { schema.execute_batch("DROP TABLE IF EXISTS sessions; DROP TABLE IF EXISTS session_text; DROP TABLE IF EXISTS session_handoffs")?; }
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    file TEXT NOT NULL,
    size INTEGER NOT NULL,
    offset INTEGER NOT NULL,
    cwd TEXT,
    entrypoint TEXT,
    custom_title TEXT,
    ai_title TEXT,
    first_prompt TEXT,
    turns INTEGER NOT NULL,
    last_at TEXT,
    started_at TEXT,
    handoff_hash TEXT,
    handoff_goal TEXT,
    mtime INTEGER,
    handoff_quote TEXT,
    summary TEXT,
    code_title TEXT
  )"#)?;
    // Version 4 keeps cached rows visible and rereads transcripts without a fingerprint to import quoted handoffs.
    if version == 3 { schema.execute_batch("ALTER TABLE sessions ADD COLUMN mtime INTEGER; ALTER TABLE sessions ADD COLUMN handoff_quote TEXT")?; }
    schema.execute_batch("CREATE TABLE IF NOT EXISTS deck_sessions (id TEXT PRIMARY KEY)")?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_org (
    session_id TEXT PRIMARY KEY,
    pinned INTEGER NOT NULL,
    space TEXT,
    tags TEXT NOT NULL
  )"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_auto (
    session_id TEXT PRIMARY KEY,
    topic TEXT,
    title TEXT
  )"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_handoffs (
    session_id TEXT NOT NULL,
    hash TEXT NOT NULL,
    goal TEXT NOT NULL,
    at TEXT NOT NULL,
    PRIMARY KEY (session_id, hash)
  )"#)?;
    schema.execute_batch(r#"CREATE INDEX IF NOT EXISTS session_handoffs_hash ON session_handoffs (hash)"#)?;
    schema.execute_batch(r#"CREATE INDEX IF NOT EXISTS session_handoffs_goal ON session_handoffs (goal)"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_links (session_id TEXT PRIMARY KEY, parent_id TEXT, origin TEXT NOT NULL)"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_group (session_id TEXT PRIMARY KEY, name TEXT NOT NULL)"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS group_workspace (name TEXT PRIMARY KEY COLLATE NOCASE, workspace TEXT NOT NULL, origin TEXT NOT NULL)"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS workspace_parent (name TEXT PRIMARY KEY COLLATE NOCASE, parent TEXT NOT NULL)"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS sidebar_icon (
        kind TEXT NOT NULL CHECK(kind IN ('workspace', 'group')),
        name TEXT NOT NULL COLLATE NOCASE,
        icon TEXT NOT NULL,
        PRIMARY KEY(kind, name)
    )"#)?;
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_archived (session_id TEXT PRIMARY KEY, at TEXT NOT NULL)"#)?;
    // Message search: a session's prompts and replies, one row per message. Folds case and accents.
    schema.execute_batch(r#"CREATE VIRTUAL TABLE IF NOT EXISTS session_text USING fts5(session_id UNINDEXED, body, tokenize = 'unicode61 remove_diacritics 2')"#)?;
    // Version 5 rereads unlinked chats started with the namespaced "/frugal:frugal" command.
    if version == 4 {
        schema.execute_batch("UPDATE sessions SET mtime = NULL WHERE handoff_quote IS NULL AND first_prompt LIKE '%frugal:frugal%'")?;
    }
    // Version 7 adds what rules read: a session's summary line, the title its first real prompt gives, and the tools and files it used.
    // Existing sessions keep showing while their transcripts are read again; the person's own tables stay.
    for column in ["summary", "code_title"] {
        let has: i64 = schema.query_row("SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = ?", [column], |r| r.get(0))?;
        if has == 0 { schema.execute_batch(&format!("ALTER TABLE sessions ADD COLUMN {column} TEXT"))?; }
    }
    schema.execute_batch(r#"CREATE TABLE IF NOT EXISTS session_tools (session_id TEXT NOT NULL, tool TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY (session_id, tool, path)) WITHOUT ROWID"#)?;
    schema.execute_batch(r#"CREATE INDEX IF NOT EXISTS session_tools_tool ON session_tools (tool)"#)?;
    // The words of the message index, for the search that forgives typos and part-words.
    schema.execute_batch(r#"CREATE VIRTUAL TABLE IF NOT EXISTS session_vocab USING fts5vocab(session_text, 'row')"#)?;
    if version >= 3 && version < 7 { schema.execute_batch("UPDATE sessions SET mtime = NULL")?; }
    schema.execute_batch("PRAGMA user_version = 7")?;
    schema.commit()?;
    Ok(db)
}

pub fn mark_deck_session(id: &str) -> Result<()> {
    mark_deck_sessions(&[id.to_owned()])
}

pub fn mark_deck_sessions(ids: &[String]) -> Result<()> {
    let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?);
    let db = open_index(&home.join(".frugal-deck").join("deck.db").to_string_lossy())?;
    save_deck_sessions(&db, ids)
}

fn save_deck_sessions(db: &Connection, ids: &[String]) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    {
        let mut save = tx.prepare("INSERT OR IGNORE INTO deck_sessions (id) VALUES (?1)")?;
        for id in ids { save.execute([id])?; }
    }
    tx.commit()?;
    Ok(())
}

fn read_lines(mut file: impl Read, start: u64, mut on_line: impl FnMut(&str)) -> std::io::Result<u64> {
    let mut chunk = vec![0; CHUNK];
    let mut pending = Vec::new();
    let mut offset = start;
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 { break; }
        pending.extend_from_slice(&chunk[..n]);
        let mut from = 0;
        while let Some(end) = pending[from..].iter().position(|&b| b == b'\n').map(|i| i + from) {
            on_line(&String::from_utf8_lossy(&pending[from..end]));
            from = end + 1;
        }
        offset += from as u64;
        pending.drain(..from);
    }
    Ok(offset)
}

fn session_id(file: &str) -> String {
    let name = Path::new(file).file_name().unwrap_or_default().to_string_lossy();
    let name = name.strip_suffix(".gz").unwrap_or(&name);
    name.strip_suffix(".jsonl").unwrap_or(name).to_owned()
}

// What message search reads: the person's prompts and Claude's replies, without tool calls, their results or meta lines.
fn message_text(record: &Value) -> Option<String> {
    let kind = record["type"].as_str()?;
    if !(kind == "user" || kind == "assistant") || truthy(&record["isSidechain"]) || truthy(&record["isMeta"]) || truthy(&record["toolUseResult"]) { return None; }
    let content = &record["message"]["content"];
    let text = match content.as_str() {
        Some(text) => text.to_owned(),
        None => content.as_array()?.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("
"),
    };
    (!text.trim().is_empty()).then_some(text)
}

// What the tool and file filters read: each tool Claude called, with the file it named (empty when it named none).
fn tool_uses(record: &Value) -> Vec<(String, String)> {
    if record["type"] != "assistant" || truthy(&record["isSidechain"]) { return Vec::new(); }
    record["message"]["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use").filter_map(|b| {
        let name = b["name"].as_str().filter(|name| !name.is_empty())?;
        let path = ["file_path", "notebook_path", "path"].iter().find_map(|key| b["input"][*key].as_str()).unwrap_or("");
        Some((name.chars().take(100).collect(), path.chars().take(500).collect()))
    }).collect()
}

fn apply_record(row: &mut Value, record: &Value, emissions: &mut Vec<Value>, handoffs: &mut Option<&mut Vec<Value>>) {
    if truthy(&record["isSidechain"]) { return; }
    let kind = record["type"].as_str().unwrap_or("");
    if kind == "custom-title" { row["custom_title"] = text(&record["customTitle"]); }
    if kind == "ai-title" { row["ai_title"] = text(&record["aiTitle"]); }
    if kind == "summary" { if let Some(summary) = record["summary"].as_str().and_then(crate::suggest::summary_title) { row["summary"] = json!(summary); } }
    if kind == "relocated" && record["relocatedCwd"].is_string() { row["cwd"] = record["relocatedCwd"].clone(); }
    if row["cwd"].is_null() { row["cwd"] = text(&record["cwd"]); }
    if row["entrypoint"].is_null() { row["entrypoint"] = text(&record["entrypoint"]); }
    let content = &record["message"]["content"];
    if kind == "user" && !truthy(&record["isMeta"]) && !truthy(&record["toolUseResult"]) {
        row["turns"] = json!(row["turns"].as_i64().unwrap() + 1);
        if row["first_prompt"].is_null() {
            row["first_prompt"] = json!(prompt_title(content));
            let block = handoff_block(first_text(content));
            row["handoff_hash"] = json!(block.as_ref().map(|b| &b.hash));
            row["handoff_goal"] = json!(block.as_ref().map(|b| &b.goal));
            row["handoff_quote"] = json!(first_text(content).as_str().and_then(|body| handoff_quote(body, true)));
        }
        if row["code_title"].is_null() { row["code_title"] = json!(first_text(content).as_str().and_then(crate::suggest::real_prompt)); }
    }
    if kind == "user" || kind == "assistant" {
        if record["timestamp"].is_string() { row["last_at"] = record["timestamp"].clone(); }
        if row["started_at"].is_null() { row["started_at"] = text(&record["timestamp"]); }
    }
    if kind == "assistant" {
        let blocks: Vec<_> = if content.is_string() { vec![content] } else {
            content.as_array().into_iter().flatten().filter(|b| b["type"] == "text").map(|b| &b["text"]).collect()
        };
        for body in &blocks {
            let Some(at) = record["timestamp"].as_str() else { continue };
            if let Some(block) = handoff_block(body) {
                emissions.push(json!({"hash": block.hash, "goal": block.goal, "at": at}));
            }
            if let Some(quote) = body.as_str().filter(|body| body.contains("Next step:")).and_then(|body| handoff_quote(body, false)) {
                emissions.push(json!({"hash": quote, "goal": quote, "at": at}));
            }
        }
        if let Some(handoffs) = handoffs {
            if record["message"]["stop_reason"] == "end_turn" {
                handoffs.push(json!({"id": row["id"], "prompt": null}));
                for body in blocks {
                    if let Some(prompt) = next_block(body) {
                        handoffs.push(json!({"id": row["id"], "prompt": prompt, "tokens": context_tokens(&record["message"]["usage"])}));
                    }
                }
            }
        }
    }
}

fn modified(metadata: &fs::Metadata) -> std::io::Result<i64> {
    let time = metadata.modified()?;
    let nanos = match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    };
    Ok(i64::try_from(nanos).map_err(std::io::Error::other)?)
}

// Accounts share transcripts through junctions and hard links, so one file can have several paths.
pub(crate) fn same_transcript(a: &str, b: &str) -> bool {
    a == b || matches!((file_id(a), file_id(b)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(windows)]
fn file_id(file: &str) -> std::io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION}};
    let file = fs::File::open(file)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle stays open for the call and `info` is a valid out pointer.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.map_err(std::io::Error::other)?;
    Ok((info.dwVolumeSerialNumber.into(), u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)))
}

#[cfg(not(windows))]
fn file_id(file: &str) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(file)?;
    Ok((metadata.dev(), metadata.ino()))
}

pub fn sync_file(db: &Connection, file: &str, handoffs: Option<&mut Vec<Value>>) -> Result<bool> {
    let metadata = fs::metadata(file)?;
    sync_transcript(db, file, metadata.len(), modified(&metadata)?, handoffs, None)
}

fn sync_transcript(db: &Connection, file: &str, size: u64, mtime: i64, mut handoffs: Option<&mut Vec<Value>>, text_rows: Option<&[i64]>) -> Result<bool> {
    let id = session_id(file);
    let mut row = all(db, "SELECT * FROM sessions WHERE id = ?", [&id])?.pop().unwrap_or(Value::Null);
    let had_row = !row.is_null();
    let stored = row["file"].as_str().map(str::to_owned);
    let same_file = stored.as_deref().is_some_and(|stored| same_transcript(stored, file));
    // The stored path stays while it names this file, so it does not flip between links.
    let path = stored.filter(|_| same_file).unwrap_or_else(|| file.to_owned());
    let old_size = row["size"].as_u64().unwrap_or_default();
    if same_file && old_size == size && row["mtime"].as_i64() == Some(mtime) { return Ok(false); }
    // An archive copy is gzipped. A restored live file shares its decoded bytes and offset.
    let copy = archive::is_copy(file);
    let restored = !copy && !same_file && row["file"].as_str().is_some_and(archive::is_copy);
    let needs_import = row["mtime"].is_null();
    let rebuild = needs_import || copy || (same_file && size <= old_size)
        || (!same_file && !restored) || size < row["offset"].as_u64().unwrap_or_default();
    if rebuild {
        // Replaying an existing transcript must not offer yesterday's handoffs again.
        if had_row { handoffs = None; }
        row = json!({"id": id, "file": file, "offset": 0, "cwd": null, "entrypoint": null, "custom_title": null,
            "ai_title": null, "first_prompt": null, "turns": 0, "last_at": null, "started_at": null,
            "handoff_hash": null, "handoff_goal": null, "handoff_quote": null, "summary": null, "code_title": null});
    }
    row["file"] = json!(path);
    row["size"] = json!(size);
    let mut emissions = Vec::new();
    let mut texts = Vec::new();
    let mut tools: HashSet<(String, String)> = HashSet::new();
    let start = row["offset"].as_u64().unwrap();
    let mut reader = fs::File::open(file)?;
    let on_line = |line: &str| {
        if let Ok(record) = serde_json::from_str::<Value>(line) {
            if record.is_object() || record.is_array() { apply_record(&mut row, &record, &mut emissions, &mut handoffs); }
            if let Some(text) = message_text(&record) { texts.push(text); }
            tools.extend(tool_uses(&record));
        }
    };
    let offset = if copy { read_lines(flate2::read::GzDecoder::new(reader), 0, on_line)? } else {
        reader.seek(SeekFrom::Start(start))?;
        read_lines(reader, start, on_line)?
    };
    row["offset"] = json!(offset);
    db.execute_batch("SAVEPOINT sync_transcript")?;
    let saved = (|| -> rusqlite::Result<()> {
        // A rebuild reads the whole transcript again, so the tools it used are replaced, never added to.
        if rebuild { db.execute("DELETE FROM session_tools WHERE session_id = ?", [&id])?; }
        if rebuild && had_row {
            db.execute("DELETE FROM session_handoffs WHERE session_id = ?", [&id])?;
            remove_session_text(db, &id, text_rows.filter(|_| needs_import))?;
        }
        db.prepare_cached(r#"INSERT OR REPLACE INTO sessions (id, file, size, offset, cwd, entrypoint, custom_title, ai_title, first_prompt, turns, last_at, started_at, handoff_hash, handoff_goal, mtime, handoff_quote, summary, code_title)
    VALUES (:id, :file, :size, :offset, :cwd, :entrypoint, :custom_title, :ai_title, :first_prompt, :turns, :last_at, :started_at, :handoff_hash, :handoff_goal, :mtime, :handoff_quote, :summary, :code_title)"#)?.execute(named_params! {
            ":id": row["id"].as_str(), ":file": row["file"].as_str(), ":size": row["size"].as_i64(), ":offset": row["offset"].as_i64(),
            ":cwd": row["cwd"].as_str(), ":entrypoint": row["entrypoint"].as_str(), ":custom_title": row["custom_title"].as_str(),
            ":ai_title": row["ai_title"].as_str(), ":first_prompt": row["first_prompt"].as_str(), ":turns": row["turns"].as_i64(),
            ":last_at": row["last_at"].as_str(), ":started_at": row["started_at"].as_str(), ":handoff_hash": row["handoff_hash"].as_str(),
            ":handoff_goal": row["handoff_goal"].as_str(), ":mtime": mtime, ":handoff_quote": row["handoff_quote"].as_str(),
            ":summary": row["summary"].as_str(), ":code_title": row["code_title"].as_str()
        })?;
        let mut save = db.prepare_cached("INSERT OR IGNORE INTO session_handoffs (session_id, hash, goal, at) VALUES (?, ?, ?, ?)")?;
        for e in emissions { save.execute(params![id, e["hash"].as_str(), e["goal"].as_str(), e["at"].as_str()])?; }
        let mut add = db.prepare_cached("INSERT INTO session_text (session_id, body) VALUES (?, ?)")?;
        for text in texts { add.execute(params![id, text])?; }
        let mut used = db.prepare_cached("INSERT OR IGNORE INTO session_tools (session_id, tool, path) VALUES (?, ?, ?)")?;
        for (tool, path) in tools { used.execute(params![id, tool, path])?; }
        Ok(())
    })();
    if saved.is_err() { db.execute_batch("ROLLBACK TO sync_transcript; RELEASE sync_transcript")?; }
    saved?;
    db.execute_batch("RELEASE sync_transcript")?;
    Ok(true)
}

fn remove_session_text(db: &Connection, id: &str, text_rows: Option<&[i64]>) -> rusqlite::Result<()> {
    if let Some(rows) = text_rows {
        let mut delete = db.prepare_cached("DELETE FROM session_text WHERE rowid = ? AND session_id = ?")?;
        for rowid in rows { delete.execute(params![rowid, id])?; }
    } else {
        db.execute("DELETE FROM session_text WHERE session_id = ?", [id])?;
    }
    Ok(())
}

fn remove_session(db: &Connection, file: &str, text_rows: Option<&[i64]>) -> Result<()> {
    let id = session_id(file);
    db.execute("DELETE FROM session_handoffs WHERE session_id = ?", [&id])?;
    db.execute("DELETE FROM session_tools WHERE session_id = ?", [&id])?;
    remove_session_text(db, &id, text_rows)?;
    db.execute("DELETE FROM sessions WHERE id = ?", [&id])?;
    Ok(())
}

pub fn scan(db: &Connection, roots: &[String], mut on_batch: impl FnMut(usize, usize)) -> Result<bool> {
    let mut known = db.prepare("SELECT id, file, size, mtime FROM sessions")?;
    let known: HashMap<String, (String, i64, Option<i64>)> = known.query_map([], |row| {
        Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
    })?.collect::<rusqlite::Result<_>>()?;
    // FTS does not index its session_id column. During migration, read the row IDs once.
    let text_rows = if known.values().any(|(_, _, mtime)| mtime.is_none()) {
        let mut rows = HashMap::<String, Vec<i64>>::new();
        let mut query = db.prepare("SELECT session_id, rowid FROM session_text")?;
        for row in query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (id, rowid) = row?;
            rows.entry(id).or_default().push(rowid);
        }
        Some(rows)
    } else { None };
    let text_rows_of = |id: &str| text_rows.as_ref().map(|rows| rows.get(id).map(Vec::as_slice).unwrap_or_default());
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for root in roots.iter().filter(|r| Path::new(r).exists()) {
        for project in fs::read_dir(root)? {
            let project = project?;
            if !project.file_type()?.is_dir() { continue; }
            for entry in fs::read_dir(project.path())? {
                let entry = entry?;
                let file = entry.path().to_string_lossy().into_owned();
                if !entry.file_type()?.is_file() || !(file.ends_with(".jsonl") || archive::is_copy(&file)) || !seen.insert(session_id(&file)) { continue; }
                files.push((file, entry));
            }
        }
    }
    let total = files.len();
    on_batch(0, total);
    let mut changed = false;
    let mut tx = db.unchecked_transaction()?;
    for (i, (file, entry)) in files.into_iter().enumerate() {
        if let Ok((size, mtime)) = entry.metadata().and_then(|metadata| Ok((metadata.len(), modified(&metadata)?))) {
            let id = session_id(&file);
            let same = known.get(&id).is_some_and(|(path, old_size, old_mtime)| {
                path == &file && u64::try_from(*old_size).ok() == Some(size) && *old_mtime == Some(mtime)
            });
            if !same {
                // The directory entry of a hard link can lag behind the file, so ask the file itself.
                let (size, mtime) = fs::metadata(&file).and_then(|metadata| Ok((metadata.len(), modified(&metadata)?))).unwrap_or((size, mtime));
                match sync_transcript(&tx, &file, size, mtime, None, text_rows_of(&id)) {
                    Ok(updated) => changed |= updated,
                    Err(error) if is_busy(&*error) => return Err(error),
                    Err(error) => crate::debug_log!("index", "Could not index {file}: {error}"),
                }
            }
        }
        let done = i + 1;
        if done.is_multiple_of(BATCH) {
            tx.commit()?;
            on_batch(done, total);
            tx = db.unchecked_transaction()?;
        }
    }
    for (id, (file, _, _)) in known {
        if !seen.contains(&id) {
            remove_session(&tx, &file, text_rows_of(&id))?;
            changed = true;
        }
    }
    tx.commit()?;
    on_batch(total, total);
    Ok(changed)
}

// Sessions whose messages hold every word, each word anywhere in the session and matched as a prefix.
// frugal: words under 2 characters are left out; add a prefix index (fts5 prefix='2 3') if short prefixes get slow.
fn fts_word(word: &str) -> Option<String> {
    (word.chars().filter(|c| c.is_alphanumeric()).count() >= 2).then(|| format!("\"{}\"*", word.replace('"', "\"\"")))
}

fn fts_terms(query: &str) -> impl Iterator<Item = String> + '_ {
    query.split_whitespace().filter_map(fts_word).take(8)
}

pub fn search_text(db: &Connection, query: &str) -> Result<Vec<String>> {
    let mut found: Option<HashSet<String>> = None;
    for term in fts_terms(query) {
        let ids: HashSet<String> = db.prepare_cached("SELECT DISTINCT session_id FROM session_text WHERE session_text MATCH ?")?
            .query_map([term], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let ids = match found { Some(before) => before.intersection(&ids).cloned().collect(), None => ids };
        if ids.is_empty() { return Ok(Vec::new()); }
        found = Some(ids);
    }
    Ok(found.into_iter().flatten().collect())
}

// The message of a session that best matches any of the queries' words, about 30 words around the match.
pub fn excerpt(db: &Connection, session_id: &str, queries: &[String]) -> Result<Option<String>> {
    let terms: Vec<String> = queries.iter().flat_map(|query| fts_terms(query)).collect();
    if terms.is_empty() { return Ok(None); }
    Ok(db.prepare_cached("SELECT snippet(session_text, 1, '', '', '…', 30) FROM session_text WHERE session_text MATCH ? AND session_id = ? ORDER BY rank LIMIT 1")?
        .query_row(params![terms.join(" OR "), session_id], |r| r.get(0)).optional()?)
}

const FIND_LIMIT: usize = 100;
const FIND_ROWS: i64 = 3000;
// Below this many results, the search also tries words like the typed ones.
const FIND_ENOUGH: usize = 5;

// The messages that match, best first by bm25, each with the words around the match.
fn ranked_messages(db: &Connection, expression: &str) -> Result<Vec<(String, f64, String)>> {
    let mut query = db.prepare_cached("SELECT session_id, bm25(session_text), snippet(session_text, 1, '', '', '…', 16) FROM session_text WHERE session_text MATCH ?1 ORDER BY rank LIMIT ?2")?;
    let rows = query.query_map(params![expression, FIND_ROWS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

// Sessions whose messages hold every expression (each in any message), best first; a lower score is a better match.
fn ranked_sessions(db: &Connection, expressions: &[String]) -> Result<Vec<(String, f64, String)>> {
    let mut found: Option<Vec<(String, f64, String)>> = None;
    for expression in expressions {
        let mut seen = HashSet::new();
        let rows: Vec<_> = ranked_messages(db, expression)?.into_iter().filter(|(id, _, _)| seen.insert(id.clone())).collect();
        found = Some(match found {
            None => rows,
            Some(before) => {
                let scores: HashMap<&str, f64> = rows.iter().map(|(id, score, _)| (id.as_str(), *score)).collect();
                before.into_iter().filter_map(|(id, score, snippet)| scores.get(id.as_str()).map(|next| (id, score + next, snippet))).collect()
            }
        });
        if found.as_ref().is_some_and(Vec::is_empty) { break; }
    }
    let mut found = found.unwrap_or_default();
    found.sort_by(|a, b| a.1.total_cmp(&b.1));
    Ok(found)
}

// The words of the index that hold `word` or are about its length, for the typo search.
fn vocabulary(db: &Connection, word: &str) -> Vec<String> {
    let length = word.chars().count() as i64;
    let like = format!("%{}%", word.replace('!', "!!").replace('%', "!%").replace('_', "!_"));
    let found = (|| -> rusqlite::Result<Vec<String>> {
        db.prepare_cached("SELECT term FROM session_vocab WHERE term LIKE ?1 ESCAPE '!' OR length(term) BETWEEN ?2 AND ?3 LIMIT 300000")?
            .query_map(params![like, length - 3, length + 3], |r| r.get(0))?.collect()
    })();
    found.unwrap_or_default()
}

// Sessions that used every tool or touched every file named, or None when no such filter was typed.
fn used(db: &Connection, column: &str, values: &[String]) -> Result<Option<HashSet<String>>> {
    let mut found: Option<HashSet<String>> = None;
    for value in values {
        let like = format!("%{}%", value.to_lowercase().replace('\\', "/").replace('!', "!!").replace('%', "!%").replace('_', "!_"));
        let sql = format!("SELECT DISTINCT session_id FROM session_tools WHERE replace(lower({column}), '\\', '/') LIKE ?1 ESCAPE '!'");
        let ids: HashSet<String> = db.prepare_cached(&sql)?.query_map([like], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        found = Some(match found { Some(before) => before.intersection(&ids).cloned().collect(), None => ids });
    }
    Ok(found)
}

// The projects folder's parent: the Claude config folder a transcript was written under. Archive copies carry no account.
fn config_dir(file: &str) -> Option<String> {
    if archive::is_copy(file) { return None; }
    let mut up = Path::new(file).ancestors();
    let projects = up.nth(2)?;
    if projects.file_name()? != "projects" { return None; }
    Some(up.next()?.to_string_lossy().replace('\\', "/").to_lowercase())
}

// What the search box finds: filters typed as folder:, account:, file:, tool:, before: and after:, then the words. Chats whose
// title or folder holds every word come first, newest first; then those whose messages do, best match first (bm25) with the
// words around the match. With few results, words like the typed ones (typos, part-words) are tried too.
// `sessions` are the listed chats and `accounts` the Claude accounts (id, name, configDir), read only for account:.
pub fn find_text(db: &Connection, sessions: &[Value], query: &str, accounts: &[Value]) -> Result<Vec<Value>> {
    let q = crate::suggest::parse_query(query);
    if q.words.is_empty() && !q.has_filters() { return Ok(Vec::new()); }
    let (files, tools) = (used(db, "path", &q.file)?, used(db, "tool", &q.tool)?);
    let dirs: Vec<Vec<String>> = q.account.iter().map(|wanted| {
        let wanted = wanted.to_lowercase();
        accounts.iter().filter(|a| a["id"].as_str().is_some_and(|id| id.to_lowercase().contains(&wanted)) || a["name"].as_str().is_some_and(|name| name.to_lowercase().contains(&wanted)))
            .filter_map(|a| a["configDir"].as_str()).map(|dir| dir.replace('\\', "/").to_lowercase()).collect()
    }).collect();
    let folders: Vec<String> = q.folder.iter().map(|folder| folder.replace('\\', "/").to_lowercase()).collect();
    let allowed: Vec<&Value> = sessions.iter().filter(|s| {
        let id = s["id"].as_str().unwrap_or("");
        let day = s["lastAt"].as_str().map_or("", |at| at.get(..10).unwrap_or(at));
        let cwd = s["cwd"].as_str().unwrap_or("").replace('\\', "/").to_lowercase();
        let account = s["file"].as_str().and_then(config_dir);
        folders.iter().all(|folder| cwd.contains(folder.as_str()))
            && dirs.iter().all(|dirs| account.as_ref().is_some_and(|account| dirs.contains(account)))
            && q.after.as_deref().is_none_or(|after| day >= after) && q.before.as_deref().is_none_or(|before| day < before)
            && files.as_ref().is_none_or(|ids| ids.contains(id)) && tools.as_ref().is_none_or(|ids| ids.contains(id))
    }).collect();
    let mut found: Vec<Value> = Vec::new();
    if q.words.is_empty() {
        found.extend(allowed.iter().take(FIND_LIMIT).map(|s| json!({"id": s["id"], "snippet": null})));
        return Ok(found);
    }
    let ids: HashSet<&str> = allowed.iter().filter_map(|s| s["id"].as_str()).collect();
    let expressions: Vec<String> = q.words.iter().filter_map(|word| fts_word(word)).take(8).collect();
    let mut hits = if expressions.is_empty() { Vec::new() } else { ranked_sessions(db, &expressions)? };
    hits.retain(|(id, _, _)| ids.contains(id.as_str()));
    let snippet = |hit: Option<&(String, f64, String)>| hit.map_or(Value::Null, |(_, _, text)| json!(single_line(text, 160)));
    let words: Vec<String> = q.words.iter().map(|word| word.to_lowercase()).collect();
    let mut seen: HashSet<String> = HashSet::new();
    for s in &allowed {
        let tags = s["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
        let text = format!("{} {} {} {}", s["title"].as_str().unwrap_or(""), s["cwd"].as_str().unwrap_or(""), s["space"].as_str().unwrap_or(""), tags).to_lowercase();
        let id = s["id"].as_str().unwrap_or("");
        if words.iter().all(|word| text.contains(word.as_str())) && seen.insert(id.to_owned()) {
            found.push(json!({"id": id, "snippet": snippet(hits.iter().find(|hit| hit.0 == id))}));
        }
    }
    for hit in &hits {
        if seen.insert(hit.0.clone()) { found.push(json!({"id": hit.0, "snippet": snippet(Some(hit))})); }
    }
    if found.len() < FIND_ENOUGH {
        let mut like: Vec<String> = Vec::new();
        for word in &words {
            let near = crate::suggest::similar_terms(word, &vocabulary(db, word), 12);
            match (near.is_empty(), fts_word(word)) {
                (false, _) => like.push(near.iter().map(|term| format!("\"{}\"", term.replace('"', "\"\""))).collect::<Vec<_>>().join(" OR ")),
                (true, Some(exact)) => like.push(exact),
                (true, None) => {}
            }
        }
        if !like.is_empty() {
            for hit in ranked_sessions(db, &like).unwrap_or_default() {
                if ids.contains(hit.0.as_str()) && seen.insert(hit.0.clone()) { found.push(json!({"id": hit.0, "snippet": snippet(Some(&hit))})); }
            }
        }
    }
    found.truncate(FIND_LIMIT);
    Ok(found)
}

fn single_line(text: &str, max: usize) -> String {
    let line = collapse_ws(text);
    if line.chars().count() <= max { line } else { line.chars().take(max).collect::<String>() + "…" }
}

pub fn open_read() -> Result<Connection> {
    let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?);
    Ok(Connection::open_with_flags(home.join(".frugal-deck").join("deck.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

pub struct ChatLinks {
    pub parents: HashMap<String, String>,
    pub ambiguous: Vec<(String, Vec<String>)>,
}

fn detected_origin(db: &Connection, row: &Value) -> Result<PickOrigin> {
    let id = row["id"].as_str().unwrap();
    let at = row["started_at"].as_str().unwrap();
    if let Some(quote) = row["quote"].as_str() {
        let mut query = db.prepare_cached("SELECT DISTINCT session_id FROM session_handoffs JOIN sessions ON id = session_id WHERE hash = ? AND at < ? AND id <> ?")?;
        let mut candidates: Vec<String> = query.query_map(params![quote, at, id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        return Ok(if candidates.len() == 1 { PickOrigin { parent: candidates.pop(), candidates } }
            else { PickOrigin { parent: None, candidates } });
    }
    let emissions = all(db, "SELECT session_id, hash, goal, at FROM session_handoffs WHERE hash = ? OR goal = ?", params![row["hash"].as_str(), row["goal"].as_str()])?;
    Ok(pick_origin(id, &row["hash"], &row["goal"], at, &emissions))
}

const ORIGIN_ROWS: &str = "SELECT id, handoff_hash AS hash, handoff_goal AS goal, handoff_quote AS quote, started_at FROM sessions WHERE (handoff_hash IS NOT NULL OR handoff_quote IS NOT NULL) AND started_at IS NOT NULL";

pub fn session_parent(db: &Connection, id: &str) -> Result<Option<String>> {
    let override_link: Option<Option<String>> = db.prepare_cached("SELECT parent_id FROM session_links WHERE session_id = ?")?
        .query_row([id], |r| r.get(0)).optional()?;
    if let Some(parent) = override_link { return Ok(parent); }
    let Some(row) = all(db, &format!("{ORIGIN_ROWS} AND id = ?"), [id])?.pop() else { return Ok(None) };
    Ok(detected_origin(db, &row)?.parent)
}

pub fn chat_links(db: &Connection) -> Result<ChatLinks> {
    let mut parents = HashMap::new();
    let mut ambiguous = Vec::new();
    for row in all(db, ORIGIN_ROWS, [])? {
        let id = row["id"].as_str().unwrap();
        let origin = detected_origin(db, &row)?;
        if let Some(parent) = origin.parent { parents.insert(id.to_owned(), parent); }
        else if !origin.candidates.is_empty() { ambiguous.push((id.to_owned(), origin.candidates)); }
    }
    for row in all(db, "SELECT session_id, parent_id FROM session_links", [])? {
        let id = row["session_id"].as_str().unwrap();
        ambiguous.retain(|(child, _)| child != id);
        if let Some(parent) = row["parent_id"].as_str() { parents.insert(id.to_owned(), parent.to_owned()); }
        else { parents.remove(id); }
    }
    Ok(ChatLinks { parents, ambiguous })
}

fn folder_key(path: &Path) -> String {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.file_name().is_some_and(|s| s != "..") { normalized.pop(); }
                else if !normalized.has_root() { normalized.push(".."); }
            }
            _ => normalized.push(part.as_os_str()),
        }
    }
    let mut key = normalized.to_string_lossy().to_lowercase();
    if !key.ends_with(std::path::MAIN_SEPARATOR) { key.push(std::path::MAIN_SEPARATOR); }
    key
}

pub fn list_index(db: &Connection) -> Result<Value> {
    let temp = folder_key(&std::env::temp_dir());
    let mut folders = HashMap::new();
    let mut sessions = Vec::new();
    for mut row in all(db, r#"SELECT id, file, cwd, COALESCE(NULLIF(custom_title, ''), NULLIF(a.title, ''), NULLIF(ai_title, ''), first_prompt, 'Untitled') AS title, last_at AS lastAt, started_at AS startedAt, turns, COALESCE(pinned, 0) AS pinned, space, COALESCE(tags, '[]') AS tags,
      CASE WHEN g.name = '' THEN NULL ELSE COALESCE(g.name, a.topic) END AS topic, NULLIF(g.name, '') AS userGroup, COALESCE(g.name = '', 0) AS noGroup, a.title AS autoTitle, NULLIF(custom_title, '') AS customTitle, NULLIF(ai_title, '') AS aiTitle, first_prompt AS firstPrompt, summary, code_title AS codeTitle, ar.at AS archivedAt,
      EXISTS(SELECT 1 FROM deck_sessions d WHERE d.id = sessions.id) AS deck
    FROM sessions LEFT JOIN session_org o ON o.session_id = id LEFT JOIN session_auto a ON a.session_id = id LEFT JOIN session_group g ON g.session_id = id LEFT JOIN session_archived ar ON ar.session_id = id
    WHERE turns > 0 AND cwd IS NOT NULL AND last_at IS NOT NULL AND COALESCE(entrypoint, '') <> 'sdk-cli'
    ORDER BY last_at DESC"#, [])? {
        let cwd = row["cwd"].as_str().unwrap();
        // Temp folders hold scripted runs. A removed folder still lists: chat::launch makes it again, empty.
        let (temporary, missing) = *folders.entry(cwd.to_owned()).or_insert_with(|| (folder_key(Path::new(cwd)).starts_with(&temp), !Path::new(cwd).exists()));
        if temporary { continue; }
        row["missing"] = json!(missing);
        row["pinned"] = json!(row["pinned"] == 1);
        row["deck"] = json!(row["deck"] == 1);
        row["noGroup"] = json!(row["noGroup"] == 1);
        row["archived"] = json!(!row["archivedAt"].is_null());
        row["stored"] = json!(archive::is_copy(row["file"].as_str().unwrap()));
        row["tags"] = serde_json::from_str(row["tags"].as_str().unwrap())?;
        sessions.push(row);
    }
    let listed: HashMap<_, _> = sessions.iter().map(|s| (s["id"].as_str().unwrap().to_owned(), s)).collect();
    let brief = |s: &Value| json!({"id": s["id"], "title": s["title"], "cwd": s["cwd"], "lastAt": s["lastAt"]});
    // Rules settle most of the joins that have several possible origins; what is left is a tie for Claude or the person.
    let settle = |info: &Value, kept: &[String]| -> Option<String> {
        let rows: Vec<&Value> = std::iter::once(info).chain(kept.iter().map(|id| listed[id])).collect();
        let accounts: Vec<Option<String>> = rows.iter().map(|s| s["file"].as_str().and_then(config_dir)).collect();
        let joined: Vec<crate::suggest::Joined> = rows.iter().zip(&accounts).map(|(s, account)| crate::suggest::Joined {
            cwd: s["cwd"].as_str().unwrap_or(""), account: account.as_deref(), started: s["startedAt"].as_str().unwrap_or(""), ended: s["lastAt"].as_str().unwrap_or(""),
        }).collect();
        crate::suggest::pick_join(&joined[0], &joined[1..]).map(|at| kept[at].clone())
    };
    let ChatLinks { mut parents, ambiguous } = chat_links(db)?;
    let mut unresolved = Vec::new();
    for (id, candidates) in ambiguous {
        let Some(info) = listed.get(&id) else { continue };
        let kept: Vec<_> = candidates.into_iter().filter(|id| listed.contains_key(id)).collect();
        if kept.len() == 1 { parents.insert(id, kept[0].clone()); }
        else if let Some(parent) = settle(info, &kept).filter(|_| kept.len() > 1) { parents.insert(id, parent); }
        else if !kept.is_empty() {
            let mut entry = brief(info);
            entry["candidates"] = json!(kept.iter().map(|id| brief(listed[id])).collect::<Vec<_>>());
            unresolved.push(entry);
        }
    }
    let listed_ids: HashSet<_> = listed.into_keys().collect();
    for session in &mut sessions {
        let id = session["id"].as_str().unwrap().to_owned();
        session["parentId"] = json!(parents.get(&id).filter(|p| listed_ids.contains(*p)));
        let mut seen = HashSet::from([id.clone()]);
        let mut at = id;
        while let Some(next) = parents.get(&at).filter(|p| listed_ids.contains(*p) && seen.insert((*p).clone())) { at = next.clone(); }
        session["chatId"] = json!(at);
    }
    let workspaces: serde_json::Map<_, _> = all(db, "SELECT name, workspace FROM group_workspace", [])?.into_iter()
        .map(|r| (r["name"].as_str().unwrap().to_owned(), r["workspace"].clone())).collect();
    let workspace_parents: serde_json::Map<_, _> = all(db, "SELECT name, parent FROM workspace_parent", [])?.into_iter()
        .map(|r| (r["name"].as_str().unwrap().to_owned(), r["parent"].clone())).collect();
    let model_workspaces: i64 = db.query_row("SELECT COUNT(*) AS n FROM group_workspace WHERE origin = 'model'", [], |r| r.get(0))?;
    let model_joins: i64 = db.query_row("SELECT COUNT(*) AS n FROM session_links WHERE origin = 'model'", [], |r| r.get(0))?;
    let mut index = json!({"workspaces": workspaces, "workspaceParents": workspace_parents, "modelWorkspaces": model_workspaces,
        "ambiguous": unresolved, "modelJoins": model_joins});
    let mut icons = json!({"workspace": {}, "group": {}});
    for row in all(db, "SELECT kind, name, icon FROM sidebar_icon", [])? {
        if let (Some(kind), Some(name), Some(icon)) = (row["kind"].as_str(), row["name"].as_str(), row["icon"].as_str()) {
            icons[kind][name] = serde_json::from_str::<Value>(icon)?;
        }
    }
    index["sidebarIcons"] = icons;
    index["sessions"] = Value::Array(sessions);
    Ok(index)
}

// What list_index shows, plus sessions run in the temp folder.
pub fn archivable(db: &Connection) -> Result<Vec<String>> {
    let mut query = db.prepare("SELECT file FROM sessions WHERE turns > 0 AND cwd IS NOT NULL AND last_at IS NOT NULL AND COALESCE(entrypoint, '') <> 'sdk-cli'")?;
    let files = query.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(files)
}

// Of the files, the ones archivable would list: what the Deck copies as soon as a transcript changes.
pub fn archivable_among(db: &Connection, files: &[String]) -> Result<Vec<String>> {
    let wanted: HashSet<&str> = files.iter().map(String::as_str).collect();
    Ok(archivable(db)?.into_iter().filter(|file| wanted.contains(file.as_str())).collect())
}

// The rows of copies the retention pruned, whose live transcript is gone too.
pub fn forget_copies(db: &Connection, copies: &[String]) -> Result<bool> {
    for copy in copies { remove_session(db, copy, None)?; }
    Ok(!copies.is_empty())
}

pub fn list_sessions(db: &Connection) -> Result<Vec<Value>> {
    Ok(list_index(db)?["sessions"].as_array().unwrap().clone())
}

fn clean_organization(input: &Value) -> Option<Value> {
    let pinned = input["pinned"].as_bool()?;
    let space = trim(input["space"].as_str()?);
    let mut tags: Vec<String> = Vec::new();
    for tag in input["tags"].as_array()? {
        let tag = trim(tag.as_str()?).trim_start_matches('#');
        if tag.is_empty() { continue; }
        if let Some(old) = tags.iter_mut().find(|old| old.to_lowercase() == tag.to_lowercase()) { *old = tag.to_owned(); }
        else { tags.push(tag.to_owned()); }
    }
    Some(json!({"pinned": pinned, "space": if space.is_empty() { None } else { Some(space) }, "tags": tags}))
}

pub fn save_organization(db: &Connection, id: &str, input: &Value) -> Result<bool> {
    let Some(clean) = clean_organization(input) else { return Ok(false) };
    if db.query_row("SELECT 1 FROM sessions WHERE id = ?", [id], |_| Ok(())).optional()?.is_none() { return Ok(false); }
    let known: Option<String> = db.query_row("SELECT space FROM session_org WHERE space = ? COLLATE NOCASE LIMIT 1",
        [clean["space"].as_str()], |r| r.get(0)).optional()?;
    db.execute("INSERT OR REPLACE INTO session_org (session_id, pinned, space, tags) VALUES (?, ?, ?, ?)",
        params![id, clean["pinned"].as_bool(), known.as_deref().or(clean["space"].as_str()), clean["tags"].to_string()])?;
    Ok(true)
}

pub fn save_automatic(db: &Connection, rows: &Value) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    {
        let mut save = tx.prepare(r#"INSERT INTO session_auto (session_id, topic, title) VALUES (?, ?, ?)
    ON CONFLICT (session_id) DO UPDATE SET topic = excluded.topic, title = COALESCE(excluded.title, title)"#)?;
        for row in rows.as_array().ok_or_else(|| crate::i18n::t("error.automatic-rows-not-array", &[]))? {
            let values = ["id", "topic", "title"].map(|key| match row.get(key) {
                Some(Value::Null) => Ok(rusqlite::types::Value::Null),
                Some(Value::String(s)) => Ok(rusqlite::types::Value::Text(s.clone())),
                Some(Value::Number(n)) => Ok(rusqlite::types::Value::Real(n.as_f64().unwrap())),
                _ => Err(crate::i18n::t("error.unsupported-sqlite-parameter", &[])),
            }).into_iter().collect::<std::result::Result<Vec<_>, _>>()?;
            save.execute(rusqlite::params_from_iter(values))?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn clear_auto_titles(db: &Connection) -> Result<()> {
    db.execute_batch("UPDATE session_auto SET title = NULL")?;
    Ok(())
}

pub struct LastLink { id: String, previous: Option<Value> }

fn reaches(db: &Connection, id: &str, from: Option<&str>) -> Result<bool> {
    let links = chat_links(db)?;
    let mut seen = HashSet::new();
    let mut at = from;
    while let Some(current) = at {
        if current == id { return Ok(true); }
        if !seen.insert(current) { break; }
        at = links.parents.get(current).map(String::as_str);
    }
    Ok(false)
}

pub fn save_link(db: &Connection, id: &str, parent: Option<&str>, origin: &str, last_link: &mut Option<LastLink>) -> Result<bool> {
    if let Some(parent) = parent {
        if parent == id || db.query_row("SELECT 1 FROM sessions WHERE id = ?", [parent], |_| Ok(())).optional()?.is_none() { return Ok(false); }
    }
    if db.query_row("SELECT 1 FROM sessions WHERE id = ?", [id], |_| Ok(())).optional()?.is_none() || reaches(db, id, parent)? { return Ok(false); }
    let previous = all(db, "SELECT parent_id, origin FROM session_links WHERE session_id = ?", [id])?.pop();
    db.execute("INSERT OR REPLACE INTO session_links (session_id, parent_id, origin) VALUES (?, ?, ?)", params![id, parent, origin])?;
    if origin == "user" { *last_link = Some(LastLink { id: id.to_owned(), previous }); }
    Ok(true)
}

pub fn undo_last_link(db: &Connection, last_link: &mut Option<LastLink>) -> Result<bool> {
    let Some(last) = last_link.as_ref() else { return Ok(false) };
    if let Some(previous) = &last.previous {
        db.execute("INSERT OR REPLACE INTO session_links (session_id, parent_id, origin) VALUES (?, ?, ?)",
            params![last.id, previous["parent_id"].as_str(), previous["origin"].as_str()])?;
    } else { db.execute("DELETE FROM session_links WHERE session_id = ?", [&last.id])?; }
    *last_link = None;
    Ok(true)
}

pub fn clear_model_links(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM session_links WHERE origin = 'model'", [])?;
    Ok(())
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == b'-' } else { c.is_ascii_hexdigit() })
}

pub fn save_group(db: &Connection, id: &str, name: Option<&str>) -> Result<bool> {
    let clean = trim(name.unwrap_or(""));
    if !is_uuid(id) || clean.encode_utf16().count() > 40 { return Ok(false); }
    db.execute("INSERT OR REPLACE INTO session_group (session_id, name) VALUES (?, ?)", params![id, clean])?;
    Ok(true)
}

fn valid_ids(ids: &Value) -> bool {
    ids.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|id| id.as_str().is_some_and(is_uuid)))
}

pub fn save_archived(db: &Connection, ids: &Value, archived: bool) -> Result<bool> {
    if !valid_ids(ids) { return Ok(false); }
    let tx = db.unchecked_transaction()?;
    for id in ids.as_array().unwrap() {
        if archived { tx.execute("INSERT OR IGNORE INTO session_archived (session_id, at) VALUES (?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))", [id.as_str()])?; }
        else { tx.execute("DELETE FROM session_archived WHERE session_id = ?", [id.as_str()])?; }
    }
    tx.commit()?;
    Ok(true)
}

pub(crate) const SIDEBAR_ICONS: &[&str] = &[
    "folder", "workspace", "topic", "terminal", "file", "chat", "tasks", "tools", "palette",
    "sparkle", "activity", "bug", "plug", "puzzle", "shield", "lock", "pin", "bell",
    "edit", "clock", "cpu", "link", "attach", "inbox",
];
pub(crate) const SIDEBAR_COLORS: &[&str] = &["amber", "rose", "violet", "blue", "teal", "green", "sky"];
pub(crate) const SIDEBAR_EMOJI: &[&str] = &[
    "🚀", "🧭", "🌱", "⚡", "🌙", "⭐", "🔥", "✨", "🪐", "🛰️", "💡", "🛠️", "🔧", "🔬", "💻", "⌨️",
    "📁", "📚", "📝", "📌", "📎", "📦", "📊", "🎯", "🎨", "🎬", "🧩", "🤖", "🛡️", "🔑", "💎", "🏷️",
    "🌍", "🌊", "⛰️", "☁️", "🍃", "🌵", "🐙", "🦊",
];
const SIDEBAR_IMAGE_LIMIT: usize = 2 * 1024 * 1024;

fn sidebar_image_mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "gif" => "image/gif",
        _ => return None,
    })
}

fn sidebar_image_ext(file: &str) -> Option<&str> {
    let (id, ext) = file.split_once('.')?;
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
    sidebar_image_mime(ext).map(|_| ext)
}

fn sidebar_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false; };
    let mut text = text.trim_start_matches('\u{feff}').trim();
    if let Some(declaration) = text.strip_prefix("<?xml ") {
        let Some((_, rest)) = declaration.split_once("?>") else { return false; };
        text = rest.trim_start();
    }
    while let Some(comment) = text.strip_prefix("<!--") {
        let Some((_, rest)) = comment.split_once("-->") else { return false; };
        text = rest.trim_start();
    }
    let Some((tag, rest)) = text.strip_prefix('<').and_then(|root| root.split_once('>')) else { return false; };
    let mut fields = tag.trim_end_matches('/').split_ascii_whitespace();
    let Some(root) = fields.next() else { return false; };
    let attr = match root.split_once(':') {
        None if root == "svg" => "xmlns".to_owned(),
        Some((prefix, "svg")) if !prefix.is_empty() => format!("xmlns:{prefix}"),
        _ => return false,
    };
    let namespace = fields.filter_map(|field| field.strip_prefix(&attr)).any(|field| {
        field == r#"="http://www.w3.org/2000/svg""# || field == "='http://www.w3.org/2000/svg'"
    });
    namespace && ((tag.ends_with('/') && rest.is_empty()) || rest.trim_end().ends_with(&format!("</{root}>")))
}

fn validate_sidebar_image(ext: &str, bytes: &[u8]) -> std::result::Result<(), &'static str> {
    if bytes.len() > SIDEBAR_IMAGE_LIMIT { return Err("sidebar.icon.error.size"); }
    let valid = match ext {
        "png" => bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
            && bytes.get(12..16) == Some(b"IHDR") && bytes.len() >= 45
            && bytes.get(bytes.len() - 8..bytes.len() - 4) == Some(b"IEND"),
        "jpg" | "jpeg" => bytes.starts_with(&[255, 216, 255])
            && bytes.get(3..).is_some_and(|body| body.windows(2).any(|pair| pair == [255, 217])),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
            && matches!(bytes.get(12..16), Some(b"VP8 " | b"VP8L" | b"VP8X"))
            && bytes.get(4..8).is_some_and(|size| u32::from_le_bytes(size.try_into().unwrap()) as usize == bytes.len() - 8),
        "gif" => (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) && bytes.len() >= 14 && bytes.last() == Some(&0x3b),
        "svg" => sidebar_svg(bytes),
        _ => false,
    };
    if valid { Ok(()) } else { Err("sidebar.icon.error.format") }
}

fn rename_sidebar_icon(db: &Connection, kind: &str, from: &str, to: &str) -> Result<()> {
    if db.execute("UPDATE OR IGNORE sidebar_icon SET name = ? WHERE kind = ? AND name = ?", params![to, kind, from])? == 0 {
        db.execute("DELETE FROM sidebar_icon WHERE kind = ? AND name = ?", params![kind, from])?;
    }
    Ok(())
}

fn save_sidebar_icon(db: &Connection, dir: &Path, kind: &str, name: &str, icon: Option<Value>, upload: Option<&str>) -> Result<()> {
    let max = match kind { "workspace" => 40, "group" => 500, _ => 0 };
    if name.is_empty() || name.encode_utf16().count() > max {
        return Err(crate::i18n::t("error.invalid-request", &[]).into());
    }
    // File writes and cleanup share the same lock, including across Deck instances.
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let Some(icon) = icon else {
        tx.execute("DELETE FROM sidebar_icon WHERE kind = ? AND name = ?", params![kind, name])?;
        tx.commit()?;
        return Ok(());
    };
    let invalid = || crate::i18n::t("error.invalid-request", &[]);
    let exists: bool = tx.query_row(if kind == "workspace" {
        "SELECT EXISTS(SELECT 1 FROM group_workspace WHERE workspace = ?1 COLLATE NOCASE
                       UNION ALL SELECT 1 FROM workspace_parent WHERE name = ?1 OR parent = ?1 COLLATE NOCASE
                       UNION ALL SELECT 1 FROM session_org WHERE space = ?1 COLLATE NOCASE)"
    } else {
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE cwd = ?1 COLLATE NOCASE
                       UNION ALL SELECT 1 FROM session_group WHERE name = ?1 COLLATE NOCASE
                       UNION ALL SELECT 1 FROM session_auto WHERE topic = ?1 COLLATE NOCASE)"
    }, [name], |row| row.get(0))?;
    if !exists { return Err(invalid().into()); }
    let style = icon["type"].as_str().ok_or_else(invalid)?;
    let color = icon["color"].as_str().filter(|color| SIDEBAR_COLORS.contains(color)).ok_or_else(invalid)?;
    let value = icon["value"].as_str().ok_or_else(invalid)?;
    let mut new_file = None;
    let value = match (style, upload) {
        ("icon", None) if SIDEBAR_ICONS.contains(&value) => value.to_owned(),
        ("emoji", None) if SIDEBAR_EMOJI.contains(&value) => value.to_owned(),
        ("image", None) if sidebar_image_ext(value).is_some() => {
            let existing: Option<String> = tx.query_row(
                "SELECT json_extract(icon, '$.value') FROM sidebar_icon WHERE kind = ? AND name = ? AND json_extract(icon, '$.type') = 'image'",
                params![kind, name], |row| row.get(0),
            ).optional()?;
            if existing.as_deref() != Some(value) { return Err(invalid().into()); }
            value.to_owned()
        }
        ("image", Some(encoded)) => {
            if encoded.len() > SIDEBAR_IMAGE_LIMIT.div_ceil(3) * 4 {
                return Err(crate::i18n::t("sidebar.icon.error.size", &[]).into());
            }
            let bytes = STANDARD.decode(encoded).map_err(|_| crate::i18n::t("sidebar.icon.error.format", &[]))?;
            validate_sidebar_image(value, &bytes).map_err(|key| crate::i18n::t(key, &[]))?;
            let mut id = [0u8; 16];
            getrandom::fill(&mut id).map_err(|error| error.to_string())?;
            let file = format!("{}.{value}", id.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
            fs::create_dir_all(dir)?;
            let path = dir.join(&file);
            let mut output = fs::File::options().write(true).create_new(true).open(&path)?;
            let result = output.write_all(&bytes).and_then(|()| output.sync_all());
            drop(output);
            if let Err(error) = result {
                let _ = fs::remove_file(&path);
                return Err(error.into());
            }
            new_file = Some(path);
            file
        }
        _ => return Err(invalid().into()),
    };
    let icon = json!({"type": style, "value": value, "color": color});
    let result = tx.execute(
        "INSERT INTO sidebar_icon (kind, name, icon) VALUES (?, ?, ?) ON CONFLICT(kind, name) DO UPDATE SET icon = excluded.icon",
        params![kind, name, icon.to_string()],
    ).and_then(|_| tx.commit());
    if result.is_err() {
        if let Some(path) = new_file { let _ = fs::remove_file(path); }
    }
    Ok(result?)
}

fn sidebar_image_dir(app: &AppHandle) -> tauri::Result<PathBuf> {
    Ok(app.path().app_data_dir()?.join("sidebar-icons"))
}

fn prune_sidebar_images(app: &AppHandle, db: &Connection) {
    let prune = || -> Result<()> {
        let dir = sidebar_image_dir(app)?;
        if !dir.exists() { return Ok(()); }
        let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        let live: HashSet<String> = {
            let mut query = tx.prepare("SELECT json_extract(icon, '$.value') FROM sidebar_icon WHERE json_extract(icon, '$.type') = 'image'")?;
            let rows = query.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let file = entry.file_name();
            if file.to_str().is_some_and(|file| sidebar_image_ext(file).is_some() && !live.contains(file)) {
                fs::remove_file(entry.path())?;
            }
        }
        tx.commit()?;
        Ok(())
    };
    if let Err(error) = prune() { crate::debug_log!("index", "Sidebar icon cleanup failed: {error}"); }
}

#[tauri::command]
pub async fn sidebar_icon_set(app: AppHandle, kind: String, name: String, icon: Option<Value>, upload: Option<String>) -> std::result::Result<(), String> {
    let dir = sidebar_image_dir(&app).map_err(|error| error.to_string())?;
    let (send, receive) = mpsc::channel();
    let index = app.state::<Index>();
    let cleanup = app.clone();
    index.run(move |db, _| {
        let result = save_sidebar_icon(db, &dir, &kind, trim(&name), icon, upload.as_deref());
        if result.is_ok() { prune_sidebar_images(&cleanup, db); }
        let changed = result.is_ok();
        let _ = send.send(result.map_err(|error| error.to_string()));
        Ok(changed)
    });
    tauri::async_runtime::spawn_blocking(move || receive.recv().map_err(|_| crate::i18n::t("error.invalid-request", &[]))?)
        .await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn sidebar_icon_image(app: AppHandle, file: String) -> std::result::Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let ext = sidebar_image_ext(&file).ok_or_else(|| crate::i18n::t("sidebar.icon.error.format", &[]))?;
        let dir = sidebar_image_dir(&app).map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        fs::File::open(dir.join(&file)).and_then(|image| image.take((SIDEBAR_IMAGE_LIMIT + 1) as u64).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        validate_sidebar_image(ext, &bytes).map_err(|key| crate::i18n::t(key, &[]))?;
        Ok(format!("data:{};base64,{}", sidebar_image_mime(ext).unwrap(), STANDARD.encode(bytes)))
    }).await.map_err(|error| error.to_string())?
}

pub fn rename_workspace(db: &Connection, from: &str, to: &str) -> Result<bool> {
    let (from, to) = (trim(from), trim(to));
    if from.is_empty() || to.is_empty() || from.encode_utf16().count() > 40 || to.encode_utf16().count() > 40 { return Ok(false); }
    let tx = db.unchecked_transaction()?;
    tx.execute("UPDATE group_workspace SET workspace = ?, origin = 'user' WHERE workspace = ? COLLATE NOCASE", params![to, from])?;
    tx.execute("UPDATE session_org SET space = ? WHERE space = ? COLLATE NOCASE", params![to, from])?;
    tx.execute("UPDATE OR REPLACE workspace_parent SET name = ? WHERE name = ? COLLATE NOCASE", params![to, from])?;
    tx.execute("UPDATE workspace_parent SET parent = ? WHERE parent = ? COLLATE NOCASE", params![to, from])?;
    tx.execute("DELETE FROM workspace_parent WHERE name = parent COLLATE NOCASE", [])?;
    rename_sidebar_icon(&tx, "workspace", from, to)?;
    tx.commit()?;
    Ok(true)
}

pub fn delete_workspace(db: &Connection, name: &str) -> Result<bool> {
    let name = trim(name);
    if name.is_empty() || name.encode_utf16().count() > 40 { return Ok(false); }
    let tx = db.unchecked_transaction()?;
    let up: Option<String> = tx.query_row("SELECT parent FROM workspace_parent WHERE name = ?", [name], |r| r.get(0)).optional()?;
    if let Some(up) = up.filter(|s| !s.is_empty()) {
        tx.execute("UPDATE workspace_parent SET parent = ? WHERE parent = ? COLLATE NOCASE", params![up, name])?;
    } else { tx.execute("DELETE FROM workspace_parent WHERE parent = ? COLLATE NOCASE", [name])?; }
    tx.execute("DELETE FROM workspace_parent WHERE name = ?", [name])?;
    tx.execute("DELETE FROM group_workspace WHERE workspace = ? COLLATE NOCASE", [name])?;
    tx.execute("UPDATE session_org SET space = NULL WHERE space = ? COLLATE NOCASE", [name])?;
    tx.execute("DELETE FROM sidebar_icon WHERE kind = 'workspace' AND name = ?", [name])?;
    tx.commit()?;
    Ok(true)
}

pub fn save_workspace_parent(db: &Connection, name: &str, parent: &str) -> Result<bool> {
    let (name, parent) = (trim(name), trim(parent));
    if name.is_empty() || name.encode_utf16().count() > 40 || parent.encode_utf16().count() > 40 { return Ok(false); }
    if parent.is_empty() {
        db.execute("DELETE FROM workspace_parent WHERE name = ?", [name])?;
        return Ok(true);
    }
    let mut find = db.prepare("SELECT parent FROM workspace_parent WHERE name = ?")?;
    let mut seen = HashSet::new();
    let mut at = Some(parent.to_owned());
    while let Some(current) = at.filter(|s| !s.is_empty()) {
        if !seen.insert(current.to_lowercase()) { break; }
        if current.to_lowercase() == name.to_lowercase() { return Ok(false); }
        at = find.query_row([current], |r| r.get::<_, String>(0)).optional()?;
    }
    db.execute("INSERT OR REPLACE INTO workspace_parent (name, parent) VALUES (?, ?)", params![name, parent])?;
    Ok(true)
}

pub fn rename_group(db: &Connection, ids: &Value, from: &str, to: &str) -> Result<bool> {
    let (from, to) = (trim(from), trim(to));
    if !valid_ids(ids) || from.is_empty() || from.encode_utf16().count() > 500 || to.is_empty() || to.encode_utf16().count() > 40 { return Ok(false); }
    let tx = db.unchecked_transaction()?;
    for id in ids.as_array().unwrap() {
        tx.execute("INSERT OR REPLACE INTO session_group (session_id, name) VALUES (?, ?)", params![id.as_str(), to])?;
    }
    if tx.execute("UPDATE OR IGNORE group_workspace SET name = ? WHERE name = ?", params![to, from])? == 0 {
        tx.execute("DELETE FROM group_workspace WHERE name = ?", [from])?;
    }
    rename_sidebar_icon(&tx, "group", from, to)?;
    tx.commit()?;
    Ok(true)
}

pub fn delete_group(db: &Connection, ids: &Value, group: &str) -> Result<bool> {
    let group = trim(group);
    if !valid_ids(ids) || group.is_empty() || group.encode_utf16().count() > 500 { return Ok(false); }
    let tx = db.unchecked_transaction()?;
    let workspace: Option<String> = tx.query_row("SELECT workspace FROM group_workspace WHERE name = ?", [group], |r| r.get(0)).optional()?;
    for id in ids.as_array().unwrap() {
        tx.execute("INSERT OR REPLACE INTO session_group (session_id, name) VALUES (?, '')", [id.as_str()])?;
    }
    if let Some(workspace) = workspace.filter(|s| !s.is_empty()) {
        let mut place = tx.prepare(r#"INSERT INTO session_org (session_id, pinned, space, tags) VALUES (?, 0, ?, '[]')
    ON CONFLICT(session_id) DO UPDATE SET space = excluded.space WHERE session_org.space IS NULL OR session_org.space = ''"#)?;
        for id in ids.as_array().unwrap() { place.execute(params![id.as_str(), workspace])?; }
    }
    tx.execute("DELETE FROM group_workspace WHERE name = ?", [group])?;
    tx.execute("DELETE FROM sidebar_icon WHERE kind = 'group' AND name = ?", [group])?;
    tx.commit()?;
    Ok(true)
}

pub fn save_workspace(db: &Connection, group: Option<&str>, workspace: Option<&str>) -> Result<bool> {
    let (Some(group), Some(workspace)) = (group, workspace) else { return Ok(false) };
    let (group, workspace) = (trim(group), trim(workspace));
    if group.is_empty() || group.encode_utf16().count() > 500 || workspace.encode_utf16().count() > 40 { return Ok(false); }
    if workspace.is_empty() { db.execute("DELETE FROM group_workspace WHERE name = ?", [group])?; }
    else { db.execute("INSERT OR REPLACE INTO group_workspace (name, workspace, origin) VALUES (?, ?, 'user')", params![group, workspace])?; }
    Ok(true)
}

pub fn save_model_workspaces(db: &Connection, rows: &Value) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    {
        let mut save = tx.prepare(r#"INSERT INTO group_workspace (name, workspace, origin) VALUES (?, ?, 'model')
    ON CONFLICT(name) DO UPDATE SET workspace = excluded.workspace WHERE origin = 'model'"#)?;
        for row in rows.as_array().ok_or_else(|| crate::i18n::t("error.workspace-rows-not-array", &[]))? {
            let (Some(group), Some(workspace)) = (row["group"].as_str(), row["workspace"].as_str()) else { continue };
            let (group, workspace) = (trim(group), trim(workspace));
            if group.is_empty() || group.encode_utf16().count() > 500 || workspace.is_empty() || workspace.encode_utf16().count() > 40 { continue; }
            save.execute(params![group, workspace])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn clear_model_workspaces(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM group_workspace WHERE origin = 'model'", [])?;
    Ok(())
}

// The indexer thread, as Electron's worker: scan, then the sidebar's edits and the watcher's changes in arrival order, each followed by a publish.
type Job = Box<dyn FnOnce(&Connection, &mut Option<LastLink>) -> Result<bool> + Send>;

enum Msg {
    Job(Job),
    Changed(PathBuf),
    Stop,
}

// frugal: the sidebar shows the newest sessions plus every organized one and every open chat, and never cuts a chat in half; the palette and resume use all of them.
const SIDEBAR_LIMIT: usize = 500;
// Past the newest 500, each topic and folder still keeps its newest few, so a busy project never hides a quieter one.
const PER_GROUP: usize = 20;
const DEBOUNCE: Duration = Duration::from_secs(1);

pub struct Index {
    state: Mutex<Value>,
    jobs: Mutex<Option<mpsc::Sender<Msg>>>,
    sidebar_days: AtomicU64,
}

impl Default for Index {
    fn default() -> Self {
        let state = json!({ "indexing": true, "sessions": [], "error": null, "ambiguous": [], "modelJoins": 0, "workspaces": {}, "workspaceParents": {}, "modelWorkspaces": 0 });
        Index { state: Mutex::new(state), jobs: Mutex::new(None), sidebar_days: AtomicU64::new(0) }
    }
}

impl Index {
    pub(crate) fn run(&self, job: impl FnOnce(&Connection, &mut Option<LastLink>) -> Result<bool> + Send + 'static) {
        if let Some(jobs) = self.jobs.lock().unwrap().as_ref() {
            let _ = jobs.send(Msg::Job(Box::new(job)));
        }
    }

    pub fn get(&self, key: &str) -> Value {
        self.state.lock().unwrap()[key].clone()
    }

    pub fn session(&self, id: &str) -> Option<Value> {
        self.state.lock().unwrap()["sessions"].as_array()?.iter().find(|s| s["id"] == id).cloned()
    }

    pub fn has_cwd(&self, cwd: &str) -> bool {
        self.state.lock().unwrap()["sessions"].as_array().is_some_and(|all| all.iter().any(|s| s["cwd"] == cwd))
    }

    pub fn set_group(&self, id: String, name: String) {
        self.run(move |db, _| save_group(db, &id, Some(&name)));
    }

    pub fn workspaces_of(&self, space: &Value, topic: Option<&str>, folder: &str) -> Vec<String> {
        workspaces_of(&self.state.lock().unwrap(), space, topic, folder)
    }

    // chats.mjs groupChats: a chat's group and workspace come from any of its sessions, so a session continued from it has them too.
    pub fn chat_place(&self, id: &str) -> (Option<String>, Value) {
        chat_place(&self.state.lock().unwrap(), id)
    }
}

fn chat_place(index: &Value, id: &str) -> (Option<String>, Value) {
    let all = index["sessions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(chat) = all.iter().find(|s| s["id"] == id).map(|s| &s["chatId"]) else { return (None, Value::Null) };
    let first = |field: &str| all.iter().filter(|s| &s["chatId"] == chat).map(|s| &s[field]).find(|v| !v.is_null()).cloned();
    let topic = first("userGroup").or_else(|| first("topic")).and_then(|t| t.as_str().map(str::to_owned)).filter(|t| !t.is_empty());
    (topic, first("space").unwrap_or(Value::Null))
}

// main.js:293-301: the chat's workspace, then each workspace it is nested in, as the sidebar places it.
fn workspaces_of(index: &Value, space: &Value, topic: Option<&str>, folder: &str) -> Vec<String> {
    let lower = |map: &Value| -> HashMap<String, String> {
        map.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_str()?.to_owned()))).collect()
    };
    let (workspaces, parents) = (lower(&index["workspaces"]), lower(&index["workspaceParents"]));
    let mut at = if space.is_null() {
        topic.and_then(|t| workspaces.get(&t.to_lowercase())).or_else(|| workspaces.get(&folder.to_lowercase())).cloned()
    } else {
        space.as_str().map(str::to_owned)
    };
    let mut chain = Vec::new();
    while let Some(name) = at.filter(|name| !name.is_empty() && chain.len() < 50) {
        at = parents.get(&name.to_lowercase()).cloned();
        chain.push(name);
    }
    chain
}

fn sidebar(index: &Value, since: Option<&str>, live: impl Fn(&str) -> bool) -> Value {
    let sessions = index["sessions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut early = |key: String| {
        let n = seen.entry(key).or_default();
        *n += 1;
        *n <= PER_GROUP
    };
    // Archived sessions show in the Archived view, unless open.
    let sessions: Vec<&Value> = sessions.iter().filter(|s| s["archived"] != true || live(s["id"].as_str().unwrap_or_default())).collect();
    let mut chats = HashSet::new();
    let mut recent = 0;
    for s in &sessions {
        let open = live(s["id"].as_str().unwrap_or_default());
        let organized = s["pinned"] == true || ["space", "userGroup"].iter().any(|key| s[*key].as_str().is_some_and(|name| !name.is_empty())) || s["tags"].as_array().is_some_and(|tags| !tags.is_empty());
        // Pinned chats and chats the user put in a space, a group or under a tag show whatever their age.
        if since.is_some_and(|since| s["lastAt"].as_str().is_none_or(|at| at < since)) && !open && !organized { continue; }
        let topic = early(format!("t:{}", s["topic"].as_str().unwrap_or_default()));
        let folder = early(format!("f:{}", s["cwd"].as_str().unwrap_or_default()));
        // A chat with a topic lists with its whole group; the caps only trim chats without one.
        let grouped = s["topic"].as_str().is_some_and(|name| !name.is_empty());
        if topic || folder || recent < SIDEBAR_LIMIT || grouped || organized || open {
            chats.insert(s["chatId"].as_str().unwrap_or_default());
        }
        recent += 1;
    }
    let mut out: serde_json::Map<_, _> = index.as_object().into_iter().flatten().filter(|(key, _)| *key != "sessions").map(|(k, v)| (k.clone(), v.clone())).collect();
    out.insert("externalCount".into(), json!(index["sessions"].as_array().into_iter().flatten().filter(|s| s["deck"] == false).count()));
    out.insert("sessions".into(), json!(sessions.iter().filter(|s| chats.contains(s["chatId"].as_str().unwrap_or_default())).collect::<Vec<_>>()));
    Value::Object(out)
}

fn sidebar_of(app: &AppHandle) -> Value {
    let chats = app.state::<Chats>();
    let index = app.state::<Index>();
    let days = index.sidebar_days.load(Ordering::Relaxed);
    let since = (days != 0).then(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        crate::elevated::iso(now.as_millis().saturating_sub(u128::from(days) * 86_400_000) as u64)
    });
    let state = index.state.lock().unwrap();
    let mut snapshot = sidebar(&state, since.as_deref(), |id| chats.is_live(id));
    snapshot["days"] = json!(days);
    snapshot
}

// Also sent when the open chats change, so a new chat shows in the sidebar before its first turn is indexed.
pub fn changed(app: &AppHandle) {
    let _ = app.emit("sessions:changed", [sidebar_of(app)]);
}

pub(crate) fn publish(app: &AppHandle, next: Value) {
    {
        let index = app.state::<Index>();
        let mut state = index.state.lock().unwrap();
        state["error"] = Value::Null;
        if let Value::Object(next) = next { state.as_object_mut().unwrap().extend(next); }
    }
    changed(app);
}

fn listed(db: &Connection, indexing: bool) -> Result<Value> {
    let mut index = list_index(db)?;
    index["cached"] = json!(true);
    index["indexing"] = json!(indexing);
    index["progress"] = Value::Null;
    Ok(index)
}

// Also restarts it, as Electron's startIndexer, when an account's projects folder joins or leaves the roots.
pub fn start(app: AppHandle) {
    let (jobs, inbox) = mpsc::channel();
    if let Some(old) = app.state::<Index>().jobs.lock().unwrap().replace(jobs.clone()) {
        let _ = old.send(Msg::Stop);
    }
    thread::spawn(move || {
        if let Err(error) = index_loop(&app, jobs, inbox) {
            publish(&app, json!({ "indexing": false, "progress": null, "error": error.to_string() }));
        }
    });
}

fn index_loop(app: &AppHandle, jobs: mpsc::Sender<Msg>, inbox: mpsc::Receiver<Msg>) -> Result<()> {
    let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?);
    let roots: Vec<PathBuf> = crate::accounts::Accounts::new(home.clone(), home.join(".codex")).claude_accounts()
        .iter().map(|a| Path::new(a["configDir"].as_str().unwrap()).join("projects")).collect();
    let file = home.join(".frugal-deck").join("deck.db").to_string_lossy().into_owned();
    // Archive copies come after the live roots, so a transcript still on disk wins.
    let names: Vec<String> = roots.iter().cloned().chain(roots.iter().filter_map(|root| archive::mirror(&home, root)))
        .map(|root| root.to_string_lossy().into_owned()).collect();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        for path in event.map(|event| event.paths).unwrap_or_default() {
            let _ = jobs.send(Msg::Changed(path));
        }
    })?;
    for root in roots.iter().filter(|root| root.exists()) {
        watcher.watch(root, RecursiveMode::Recursive)?;
    }

    let started = Instant::now();
    let db = until_free(|| {
        let db = open_index(&file)?;
        prune_sidebar_images(app, &db);
        publish(app, listed(&db, true)?);
        crate::debug_log!("index", "Cached sidebar ready in {:?}", started.elapsed());
        let mut last = Instant::now();
        let changed = scan(&db, &names, |done, total| {
            if last.elapsed() >= Duration::from_secs(1) && done < total {
                last = Instant::now();
                let progress = json!({ "done": done, "total": total });
                app.state::<Index>().state.lock().unwrap()["progress"] = progress.clone();
                let _ = app.emit("sessions:progress", [progress]);
            }
        })?;
        if changed { publish(app, listed(&db, false)?); }
        else { publish(app, json!({ "indexing": false, "progress": null })); }
        Ok(db)
    }, |error| publish(app, json!({ "indexing": true, "error": error.to_string() })), RETRY)?;
    crate::debug_log!("index", "Startup scan and sidebar ready in {:?}", started.elapsed());

    // Subagent transcripts live one level deeper and are not sessions.
    let session_file = |path: &Path| path.to_string_lossy().ends_with(".jsonl") && roots.iter().any(|root| path.strip_prefix(root).is_ok_and(|rel| rel.components().count() == 2));

    let mut last_link = None;
    let mut pending = HashSet::new();
    let mut due: Option<Instant> = None;
    loop {
        let msg = match due {
            Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(Msg::Job(job)) => match job(&db, &mut last_link) {
                Ok(true) => report(app, listed(&db, false)),
                Ok(false) => {}
                Err(error) => report(app, Err(error)),
            },
            Ok(Msg::Changed(path)) if session_file(&path) => {
                pending.insert(path);
                due.get_or_insert_with(|| Instant::now() + DEBOUNCE);
            }
            Ok(Msg::Changed(_)) => {}
            Ok(Msg::Stop) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                due = None;
                let mut handoffs = Vec::new();
                let mut changed = Vec::new();
                let swept = pending.drain().try_for_each(|path| {
                    let file = path.to_string_lossy();
                    if path.exists() { changed.push(file.clone().into_owned()); }
                    if sync_file(&db, &file, Some(&mut handoffs)).is_err() && !path.exists() {
                        match archive::copy_path(&home, &path).filter(|copy| copy.exists()) {
                            Some(copy) => { sync_file(&db, &copy.to_string_lossy(), None)?; }
                            None => remove_session(&db, &file, None)?,
                        }
                    }
                    Ok(())
                });
                handoff::offer_handoffs(app, handoffs);
                // The Deck's copy follows the transcript at once, not only when Claude Code would delete it.
                if let Ok(files) = archivable_among(&db, &changed) {
                    if !files.is_empty() {
                        let (app, home) = (app.clone(), home.clone());
                        thread::spawn(move || archive::copy_all(&app, &home, &files, archive::IDLE));
                    }
                }
                report(app, swept.and_then(|()| listed(&db, false)));
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

// A failed write or read shows as the sidebar error until the next change, instead of stopping the index.
fn report(app: &AppHandle, next: Result<Value>) {
    if let Err(error) = &next { crate::debug_log!("index", "error: {error:#}"); }
    publish(app, next.unwrap_or_else(|error| json!({ "error": error.to_string() })));
}

const RETRY: Duration = Duration::from_secs(5);

// Another instance can hold deck.db past busy_timeout at startup; waiting beats an index that stays dead until restart.
fn until_free<T>(mut attempt: impl FnMut() -> Result<T>, mut busy: impl FnMut(&dyn std::error::Error), pause: Duration) -> Result<T> {
    loop {
        match attempt() {
            Err(error) if is_busy(&*error) => {
                busy(&*error);
                thread::sleep(pause);
            }
            done => return done,
        }
    }
}

fn is_busy(error: &(dyn std::error::Error + 'static)) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(error.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()), Some(DatabaseBusy | DatabaseLocked))
}

#[tauri::command]
pub fn sessions_get(app: AppHandle, days: u64) -> Value {
    let days = if matches!(days, 0 | 7 | 30 | 90) { days } else { 0 };
    app.state::<Index>().sidebar_days.store(days, Ordering::Relaxed);
    sidebar_of(&app)
}

#[tauri::command]
pub fn sessions_all(index: State<Index>, ids: Option<HashSet<String>>) -> Value {
    let state = index.state.lock().unwrap();
    let sessions = &state["sessions"];
    match ids {
        None => sessions.clone(),
        Some(ids) => json!(sessions.as_array().into_iter().flatten().filter(|s| s["id"].as_str().is_some_and(|id| ids.contains(id))).collect::<Vec<_>>()),
    }
}

// The palette's search: ranked chats, each with the words around the match in its messages.
#[tauri::command]
pub async fn sessions_find(app: AppHandle, query: String) -> std::result::Result<Vec<Value>, String> {
    if query.encode_utf16().count() > 500 { return Ok(Vec::new()); }
    tauri::async_runtime::spawn_blocking(move || {
        (|| -> Result<Vec<Value>> {
            let sessions = app.state::<Index>().get("sessions");
            let accounts = if query.to_lowercase().contains("account:") {
                let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?);
                crate::accounts::Accounts::new(home.clone(), home.join(".codex")).claude_accounts()
            } else { Vec::new() };
            find_text(&open_read()?, sessions.as_array().map_or(&[][..], Vec::as_slice), &query, &accounts)
        })().map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn sessions_search(query: String) -> std::result::Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || open_read().and_then(|db| search_text(&db, &query)).map_err(|e| e.to_string()))
        .await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn import_sessions(index: State<Index>, ids: Vec<String>) -> std::result::Result<(), String> {
    if ids.len() > 100000 || ids.iter().any(|id| id.is_empty()) {
        return Err(crate::i18n::t("error.invalid-session-ids", &[]));
    }
    mark_deck_sessions(&ids).map_err(|e| e.to_string())?;
    index.run(|_, _| Ok(true));
    Ok(())
}

#[tauri::command]
pub fn sessions_organize(index: State<Index>, id: String, organization: Value) {
    index.run(move |db, _| save_organization(db, &id, &organization));
}

#[tauri::command]
pub fn sessions_set_group(index: State<Index>, id: String, name: Option<String>) {
    index.run(move |db, _| save_group(db, &id, name.as_deref()));
}

#[tauri::command]
pub fn sessions_set_workspace(index: State<Index>, group: Option<String>, workspace: Option<String>) {
    index.run(move |db, _| save_workspace(db, group.as_deref(), workspace.as_deref()));
}

#[tauri::command]
pub fn workspaces_set_parent(index: State<Index>, name: String, parent: String) {
    index.run(move |db, _| save_workspace_parent(db, &name, &parent));
}

#[tauri::command]
pub fn workspaces_rename(app: AppHandle, accounts: State<Mutex<crate::accounts::Accounts>>, index: State<Index>, from: String, to: String) -> std::result::Result<(), String> {
    if !from.is_empty() && !to.is_empty() {
        let mut a = accounts.lock().unwrap();
        a.rename_mcp_scope("workspace", &from, &to).and_then(|()| crate::accounts::publish(&app, &mut a)).map_err(|e| e.to_string())?;
    }
    index.run(move |db, _| {
        let changed = rename_workspace(db, &from, &to)?;
        if changed { prune_sidebar_images(&app, db); }
        Ok(changed)
    });
    Ok(())
}

#[tauri::command]
pub fn workspaces_delete(app: AppHandle, index: State<Index>, name: String) {
    index.run(move |db, _| {
        let changed = delete_workspace(db, &name)?;
        if changed { prune_sidebar_images(&app, db); }
        Ok(changed)
    });
}

#[tauri::command]
pub fn groups_rename(app: AppHandle, accounts: State<Mutex<crate::accounts::Accounts>>, index: State<Index>, ids: Value, from: String, to: String) -> std::result::Result<(), String> {
    if !from.is_empty() && !to.is_empty() {
        let mut a = accounts.lock().unwrap();
        a.rename_mcp_scope("group", &from, &to).and_then(|()| crate::accounts::publish(&app, &mut a)).map_err(|e| e.to_string())?;
    }
    index.run(move |db, _| {
        let changed = rename_group(db, &ids, &from, &to)?;
        if changed { prune_sidebar_images(&app, db); }
        Ok(changed)
    });
    Ok(())
}

#[tauri::command]
pub fn groups_delete(app: AppHandle, index: State<Index>, ids: Value, group: String) {
    index.run(move |db, _| {
        let changed = delete_group(db, &ids, &group)?;
        if changed { prune_sidebar_images(&app, db); }
        Ok(changed)
    });
}

#[tauri::command]
pub fn sessions_set_archived(app: AppHandle, index: State<Index>, ids: Value, archived: bool) {
    if archived && valid_ids(&ids) {
        let wanted: HashSet<&str> = ids.as_array().unwrap().iter().filter_map(Value::as_str).collect();
        let files: Vec<String> = index.state.lock().unwrap()["sessions"].as_array().into_iter().flatten()
            .filter(|s| s["id"].as_str().is_some_and(|id| wanted.contains(id))).filter_map(|s| s["file"].as_str().map(str::to_owned)).collect();
        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            let app = app.clone();
            thread::spawn(move || archive::copy_all(&app, &home, &files, archive::IDLE));
        }
    }
    index.run(move |db, _| save_archived(db, &ids, archived));
}

#[tauri::command]
pub fn workspaces_clear(index: State<Index>) {
    index.run(|db, _| clear_model_workspaces(db).map(|()| true));
}

#[tauri::command]
pub fn sessions_link(index: State<Index>, id: String, parent_id: Option<String>) {
    index.run(move |db, last_link| save_link(db, &id, parent_id.as_deref(), "user", last_link));
}

#[tauri::command]
pub fn sessions_undo_link(index: State<Index>) {
    index.run(|db, last_link| undo_last_link(db, last_link).map(|_| true));
}

#[tauri::command]
pub fn joins_clear(index: State<Index>) {
    index.run(|db, _| clear_model_links(db).map(|()| true));
}

#[tauri::command]
pub fn topics_restore_titles(index: State<Index>) {
    index.run(|db, _| clear_auto_titles(db).map(|()| true));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            loop {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
                let path = std::env::temp_dir().join(format!("deck-index-{}-{stamp}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{e}"),
                }
            }
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let resolved = self.0.canonicalize().unwrap();
            assert_eq!(resolved.parent().unwrap(), std::env::temp_dir().canonicalize().unwrap());
            fs::remove_dir_all(resolved).unwrap();
        }
    }

    struct Fixture { db: Connection, dir: TempDir, cwd: String }
    fn id(n: impl std::fmt::Display) -> String { format!("00000000-0000-4000-8000-00000000000{n}") }
    fn line(record: Value) -> String { format!("{record}\n") }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new();
            fs::create_dir_all(dir.0.join("projects/p")).unwrap();
            let db = open_index(dir.0.join("nested/deck.db").to_str().unwrap()).unwrap();
            let cwd = std::env::home_dir().unwrap().to_string_lossy().into_owned();
            Self { db, dir, cwd }
        }
        fn file(&self, n: impl std::fmt::Display) -> String {
            self.dir.0.join("projects/p").join(format!("{}.jsonl", id(n))).to_string_lossy().into_owned()
        }
        fn user(&self, content: &str, timestamp: &str) -> String { self.user_extra(content, timestamp, json!({})) }
        fn user_extra(&self, content: &str, timestamp: &str, extra: Value) -> String {
            let mut record = json!({"type": "user", "cwd": self.cwd, "entrypoint": "cli", "timestamp": timestamp, "message": {"content": content}});
            record.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            line(record)
        }
        fn write(&self, n: impl std::fmt::Display, body: &str) { fs::write(self.file(n), body).unwrap(); }
        fn append(&self, n: impl std::fmt::Display, body: &str) {
            fs::OpenOptions::new().append(true).open(self.file(n)).unwrap().write_all(body.as_bytes()).unwrap();
        }
        fn sync(&self, n: impl std::fmt::Display) -> bool { sync_file(&self.db, &self.file(n), None).unwrap() }
        fn row(&self, n: impl std::fmt::Display) -> Value {
            all(&self.db, "SELECT * FROM sessions WHERE id = ?", [id(n)]).unwrap().pop().unwrap_or(Value::Null)
        }
        fn index(&self) -> Value { list_index(&self.db).unwrap() }
        fn session(&self, n: impl std::fmt::Display) -> Value {
            list_sessions(&self.db).unwrap().into_iter().find(|s| s["id"] == id(&n)).unwrap()
        }
        fn listed(&self) -> Vec<Value> { list_sessions(&self.db).unwrap().iter().map(|s| s["id"].clone()).collect() }
        fn scan(&self) {
            scan(&self.db, &[self.dir.0.join("projects").to_string_lossy().into_owned()], |_, _| {}).unwrap();
        }
        fn partial(&self) {
            save_group(&self.db, &id(1), Some(" Manual ")).unwrap();
            self.write(1, &(self.user("first nai\u{308}ve prompt", "2026-01-01T00:00:00Z") + "{\"type\":\"user\",\"cwd\""));
            self.sync(1);
        }
        fn finish_line(&self) {
            self.append(1, &(":\"x\"}\nnot json\nnull\n".to_owned() + &line(json!({"type": "something-new", "sessionId": id(1)}))
                + &self.user("second", "2026-01-02T00:00:00Z")));
            self.sync(1);
        }
        fn complete(&self) { self.partial(); self.finish_line(); }
        fn short(&self) {
            self.complete();
            self.write(1, &self.user("short", "2026-02-01T00:00:00Z"));
            self.sync(1);
        }
        fn filtered(&self) {
            self.short();
            self.write(2, &(self.user_extra("x", "2026-03-01T00:00:00Z", json!({"toolUseResult": {}}))
                + &self.user_extra("y", "2026-03-01T00:00:00Z", json!({"isMeta": true}))
                + &self.user_extra("z", "2026-03-01T00:00:00Z", json!({"isSidechain": true}))));
            self.write(3, &self.user_extra("sdk", "2026-03-02T00:00:00Z", json!({"entrypoint": "sdk-cli"})));
            self.write(4, &self.user_extra("gone", "2026-03-03T00:00:00Z", json!({"cwd": self.dir.0.join("missing")})));
            self.write(5, &self.user_extra("temp", "2026-03-04T00:00:00Z", json!({"cwd": self.dir.0})));
            self.write(6, &(self.user("recent", "2026-03-05T00:00:00Z") + &line(json!({"type": "relocated", "relocatedCwd": Path::new(&self.cwd).parent().unwrap()}))));
            self.scan();
        }
        fn seed_handoff(&self) {
            self.write(9, &(self.user("seed", "2026-03-31T00:00:00Z") + &line(json!({"type": "assistant", "timestamp": "2026-04-01T00:00:00Z",
                "message": {"content": [{"type": "text", "text": format!("Picking up:\n{HAND}")}]}}))));
            self.sync(9);
        }
        fn continuations(&self) {
            self.write(10, &(self.user(HAND, "2026-04-02T00:00:00Z") + &self.user("go on 10", "2026-04-03T00:00:00.000Z")));
            self.write(11, &(self.user(HAND, "2026-04-04T00:00:00Z") + &self.user("go on 11", "2026-04-05T00:00:00.000Z")));
            self.sync(10);
            self.sync(11);
        }
        fn joined(&self) { self.seed_handoff(); self.continuations(); }
    }

    const HAND: &str = "Goal: Fix the deck\nDone: built\nPending: reviewed";

    #[test]
    fn deck_sessions_are_boolean_and_survive_scans() {
        let f = Fixture::new();
        f.short();
        assert_eq!(f.session(1)["deck"], false);
        save_deck_sessions(&f.db, &[id(1)]).unwrap();
        f.scan();
        assert_eq!(f.session(1)["deck"], true);
        fs::remove_file(f.file(1)).unwrap();
        f.scan();
        f.write(1, &f.user("restored", "2026-02-01T00:00:00Z"));
        f.scan();
        assert_eq!(f.session(1)["deck"], true);
        assert!(listed(&f.db, false).unwrap()["progress"].is_null());
    }

    #[test]
    fn mark_deck_sessions_imports_two_ids() {
        let f = Fixture::new();
        f.write(1, &f.user("first", "2026-02-01T00:00:00Z"));
        f.write(2, &f.user("second", "2026-02-02T00:00:00Z"));
        f.scan();
        assert_eq!(f.session(1)["deck"], false);
        assert_eq!(f.session(2)["deck"], false);
        save_deck_sessions(&f.db, &[id(1), id(2)]).unwrap();
        save_deck_sessions(&f.db, &[id(1), id(2)]).unwrap();
        assert_eq!(f.session(1)["deck"], true);
        assert_eq!(f.session(2)["deck"], true);
        assert_eq!(f.db.query_row("SELECT count(*) FROM deck_sessions", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        f.db.execute_batch("CREATE TRIGGER reject_deck_session BEFORE INSERT ON deck_sessions WHEN NEW.id = 'reject' BEGIN SELECT RAISE(ABORT, 'rejected'); END").unwrap();
        assert!(save_deck_sessions(&f.db, &[id(3), "reject".into()]).is_err());
        assert_eq!(f.db.query_row("SELECT count(*) FROM deck_sessions", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn read_beside_other_instance_lock() {
        let dir = TempDir::new();
        let file = dir.0.join("deck.db");
        let (db, other) = (open_index(file.to_str().unwrap()).unwrap(), open_index(file.to_str().unwrap()).unwrap());
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        other.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn retry_while_other_instance_locks() {
        let dir = TempDir::new();
        let file = dir.0.join("deck.db");
        let (db, other) = (open_index(file.to_str().unwrap()).unwrap(), open_index(file.to_str().unwrap()).unwrap());
        db.busy_timeout(Duration::ZERO).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let mut waits = 0;
        until_free(|| Ok(db.execute_batch("DELETE FROM sessions")?), |_| {
            waits += 1;
            other.execute_batch("ROLLBACK").unwrap();
        }, Duration::ZERO).unwrap();
        assert_eq!(waits, 1);
        assert!(until_free(|| -> Result<()> { Err("broken".into()) }, |_| panic!("not busy"), Duration::ZERO).is_err());
    }

    // indexer.check.js:23-30: 4 assertions ported, 2 typed-input skips.
    #[test]
    fn group_before_transcript() {
        let f = Fixture::new();
        assert!(save_group(&f.db, &id(1), Some(" Manual ")).unwrap());
        assert_eq!(f.row(1), Value::Null);
        assert!(!save_group(&f.db, "not-a-uuid", Some("Deck")).unwrap());
        // Skipped indexer.check.js:27: numeric ID 1 cannot be passed to &str.
        // Skipped indexer.check.js:28: numeric name 1 cannot be passed to Option<&str>.
        assert!(!save_group(&f.db, &id(1), Some(&"x".repeat(41))).unwrap());
    }

    // indexer.check.js:31-38: 4 assertions ported.
    #[test]
    fn half_written_multibyte_prompt() {
        let f = Fixture::new();
        save_group(&f.db, &id(1), Some(" Manual ")).unwrap();
        f.write(1, &(f.user("first nai\u{308}ve prompt", "2026-01-01T00:00:00Z") + "{\"type\":\"user\",\"cwd\""));
        assert!(f.sync(1));
        assert_eq!(f.row(1)["turns"], 1);
        assert_eq!(f.row(1)["first_prompt"], "first nai\u{308}ve prompt");
        assert!(f.row(1)["offset"].as_u64().unwrap() < f.row(1)["size"].as_u64().unwrap());
    }

    // indexer.check.js:39-57: 13 assertions ported.
    #[test]
    fn completed_line_unknown_records_and_group_overrides() {
        let f = Fixture::new();
        f.partial();
        f.finish_line();
        assert_eq!(f.row(1)["turns"], 3);
        assert_eq!(f.row(1)["first_prompt"], "first nai\u{308}ve prompt");
        assert_eq!(f.row(1)["last_at"], "2026-01-02T00:00:00Z");
        assert_eq!(f.session(1)["userGroup"], "Manual");
        save_automatic(&f.db, &json!([{"id": id(1), "topic": "Automatic", "title": null}])).unwrap();
        assert_eq!(f.session(1)["topic"], "Manual");
        assert!(save_group(&f.db, &id(1), None).unwrap());
        assert_eq!(f.session(1)["userGroup"], Value::Null);
        assert_eq!(f.session(1)["topic"], Value::Null);
        assert_eq!(f.session(1)["noGroup"], true);
        assert!(save_group(&f.db, &id(1), Some("Manual")).unwrap());
        assert!(save_group(&f.db, &id(1), Some("  ")).unwrap());
        assert_eq!(f.session(1)["topic"], Value::Null);
        assert_eq!(f.session(1)["noGroup"], true);
    }

    // indexer.check.js:58-60: 1 assertions ported.
    #[test]
    fn same_size_skipped() {
        let f = Fixture::new();
        f.complete();
        assert!(!f.sync(1));
    }

    // indexer.check.js:61-65: 1 assertions ported.
    #[test]
    fn resume_records_do_not_bump_date() {
        let f = Fixture::new();
        f.complete();
        f.append(1, &(line(json!({"type": "mode", "mode": "x"})) + &line(json!({"type": "last-prompt", "timestamp": "2026-09-09T00:00:00Z"}))));
        f.sync(1);
        assert_eq!(f.row(1)["last_at"], "2026-01-02T00:00:00Z");
    }

    // indexer.check.js:66-73: 2 assertions ported.
    #[test]
    fn custom_title_beats_ai_and_last_custom_wins() {
        let f = Fixture::new();
        f.complete();
        f.append(1, &line(json!({"type": "ai-title", "aiTitle": "ai"})));
        f.sync(1);
        assert_eq!(f.session(1)["title"], "ai");
        f.append(1, &(line(json!({"type": "custom-title", "customTitle": "one"})) + &line(json!({"type": "custom-title", "customTitle": "two"}))));
        f.sync(1);
        assert_eq!(f.session(1)["title"], "two");
    }

    // indexer.check.js:74-80: 3 assertions ported.
    #[test]
    fn shrinking_file_restarts_index() {
        let f = Fixture::new();
        f.complete();
        f.append(1, &(line(json!({"type": "ai-title", "aiTitle": "ai"})) + &line(json!({"type": "custom-title", "customTitle": "one"}))
            + &line(json!({"type": "custom-title", "customTitle": "two"}))));
        f.sync(1);
        f.write(1, &f.user("short", "2026-02-01T00:00:00Z"));
        f.sync(1);
        assert_eq!(f.row(1)["turns"], 1);
        assert_eq!(f.row(1)["first_prompt"], "short");
        assert_eq!(f.row(1)["custom_title"], Value::Null);
    }

    // indexer.check.js:81-91: 3 assertions ported.
    #[test]
    fn listing_filters_turns_origins_and_folders() {
        let f = Fixture::new();
        f.filtered();
        assert_eq!(f.row(2)["turns"], 0);
        assert_eq!(f.listed(), vec![json!(id(6)), json!(id(1))]);
        assert_eq!(f.session(6)["cwd"], json!(Path::new(&f.cwd).parent().unwrap()));
    }

    // indexer.check.js:92-104: 8 assertions ported.
    #[test]
    fn scan_drops_missing_transcripts_and_prompt_titles() {
        let f = Fixture::new();
        f.filtered();
        assert!(save_group(&f.db, &id(6), Some("Kept")).unwrap());
        fs::remove_file(f.file(6)).unwrap();
        f.scan();
        assert_eq!(f.row(6), Value::Null);
        assert_eq!(all(&f.db, "SELECT name FROM session_group WHERE session_id = ?", [id(6)]).unwrap()[0]["name"], "Kept");
        assert_eq!(f.listed(), vec![json!(id(1))]);
        assert_eq!(prompt_title(&json!("<command-message>a</command-message>\n<command-name>/frugal</command-name>\n<command-args>code\nGoal: Move to the org\nDone:</command-args>")).as_deref(), Some("Move to the org"));
        assert_eq!(prompt_title(&json!("<command-name>/usage</command-name><command-args></command-args>")).as_deref(), Some("/usage"));
        assert_eq!(prompt_title(&json!([{"type": "image"}, {"type": "text", "text": "hello  world"}])).as_deref(), Some("hello world"));
        assert_eq!(prompt_title(&json!([{"type": "image"}])), None);
    }

    // indexer.check.js:105-131: 17 assertions ported, 1 typed-input skips.
    #[test]
    fn organization_validation_defaults_and_persistence() {
        let f = Fixture::new();
        f.filtered();
        assert!(!save_organization(&f.db, "nope", &json!({"pinned": false, "space": "", "tags": []})).unwrap());
        // Skipped indexer.check.js:107: numeric ID 123 cannot be passed to &str.
        assert!(!save_organization(&f.db, &id(1), &json!({"pinned": "x", "space": "", "tags": []})).unwrap());
        assert!(!save_organization(&f.db, &id(1), &json!({"pinned": true, "space": "", "tags": "a"})).unwrap());
        assert!(save_organization(&f.db, &id(1), &json!({"pinned": true, "space": " Work ", "tags": [" a ", "#a", "A", "b", ""]})).unwrap());
        let s = f.session(1);
        assert_eq!(s["pinned"], true);
        assert_eq!(s["space"], "Work");
        assert_eq!(s["tags"].as_array().unwrap().len(), 2);
        assert_eq!(s["tags"].as_array().unwrap().iter().filter(|t| t.as_str().unwrap().to_lowercase() == "a").count(), 1);
        assert!(s["tags"].as_array().unwrap().contains(&json!("b")));
        f.write(7, &f.user("no org", "2026-03-06T00:00:00Z"));
        f.sync(7);
        let unorg = f.session(7);
        assert_eq!(unorg["pinned"], false);
        assert_eq!(unorg["space"], Value::Null);
        assert_eq!(unorg["tags"], json!([]));
        assert!(save_organization(&f.db, &id(3), &json!({"pinned": false, "space": "work", "tags": []})).unwrap());
        assert_eq!(all(&f.db, "SELECT space FROM session_org WHERE session_id = ?", [id(3)]).unwrap()[0]["space"], "Work");
        f.append(1, &f.user("third", "2026-02-02T00:00:00Z"));
        f.sync(1);
        let s = f.session(1);
        assert_eq!(s["pinned"], true);
        assert_eq!(s["space"], "Work");
        assert_eq!(s["tags"].as_array().unwrap().len(), 2);
    }

    // indexer.check.js:132-152: 10 assertions ported.
    #[test]
    fn organizer_titles_preserve_topic_and_user_priority() {
        let f = Fixture::new();
        f.write(8, &f.user("original", "2026-03-07T00:00:00Z"));
        f.sync(8);
        assert_eq!(f.session(8)["topic"], Value::Null);
        save_automatic(&f.db, &json!([{"id": id(8), "topic": "Deck", "title": "Better title"}])).unwrap();
        assert_eq!(f.session(8)["topic"], "Deck");
        assert_eq!(f.session(8)["title"], "Better title");
        save_automatic(&f.db, &json!([{"id": id(8), "topic": "Other", "title": null}])).unwrap();
        assert_eq!(f.session(8)["topic"], "Other");
        assert_eq!(f.session(8)["title"], "Better title");
        clear_auto_titles(&f.db).unwrap();
        assert_eq!(f.session(8)["title"], "original");
        assert_eq!(f.session(8)["autoTitle"], Value::Null);
        assert_eq!(f.session(8)["topic"], "Other");
        save_automatic(&f.db, &json!([{"id": id(8), "topic": "Other", "title": "Better title"}])).unwrap();
        f.append(8, &line(json!({"type": "custom-title", "customTitle": "mine"})));
        f.sync(8);
        assert_eq!(f.session(8)["title"], "mine");
        assert_eq!(f.session(8)["topic"], "Other");
    }

    // indexer.check.js:153-180: 15 assertions ported.
    #[test]
    fn handoff_joins_share_chat_root() {
        let f = Fixture::new();
        f.seed_handoff();
        assert_eq!(f.row(9)["handoff_hash"], Value::Null);
        assert_eq!(f.row(9)["started_at"], "2026-03-31T00:00:00Z");
        assert_eq!(all(&f.db, "SELECT session_id, goal, at FROM session_handoffs", []).unwrap(),
            vec![json!({"session_id": id(9), "goal": "Fix the deck", "at": "2026-04-01T00:00:00Z"})]);
        f.continuations();
        assert_eq!(f.row(10)["handoff_hash"], f.row(11)["handoff_hash"]);
        assert_eq!(all(&f.db, "SELECT hash FROM session_handoffs", []).unwrap()[0]["hash"], f.row(10)["handoff_hash"]);
        assert_eq!(f.row(10)["started_at"], "2026-04-02T00:00:00Z");
        let links = chat_links(&f.db).unwrap();
        assert_eq!(links.parents.get(&id(10)), Some(&id(9)));
        assert_eq!(links.parents.get(&id(11)), Some(&id(9)));
        assert_eq!(links.ambiguous, vec![]);
        assert_eq!(f.session(10)["parentId"], id(9));
        assert_eq!(f.session(10)["chatId"], id(9));
        assert_eq!(f.session(11)["chatId"], id(9));
        assert_eq!(f.session(9)["parentId"], Value::Null);
        assert_eq!(f.session(9)["chatId"], id(9));
        assert_eq!(f.index()["modelJoins"], 0);
    }

    #[test]
    fn startup_imports_only_an_unambiguous_quoted_handoff() {
        let mut f = Fixture::new();
        let block = "Goal: Keep the chat together\nDone 11-04: Indexed the transcript\nPending 11-05, in order: Restore tabs\nNext step: Resume the chat";
        let reply = |body: &str, at: &str| line(json!({"type": "assistant", "timestamp": at, "message": {"content": body}}));
        let started = "2026-11-05T00:00:00Z";
        let sent = "2026-11-05T00:01:00Z";
        f.write(1, &(f.user("start", started) + &reply(&format!("Here is the handoff.\n{block}\nUsage: before"), sent)));
        f.write(2, &f.user(&format!("{block}\nUsage: after"), "2026-11-05T00:02:00Z"));
        f.write(3, &f.user(&block.replace("Restore tabs", "Different work"), "2026-11-05T00:03:00Z"));
        f.write(4, &(f.user("start", started) + &f.user(block, sent)));
        f.write(5, &(f.user("start", started) + &reply(block, "2026-11-05T00:04:00Z")));
        f.scan();
        f.db.execute_batch("ALTER TABLE sessions DROP COLUMN handoff_quote; ALTER TABLE sessions DROP COLUMN mtime;
            DELETE FROM session_handoffs WHERE hash LIKE 'quote:%'; PRAGMA user_version = 3;").unwrap();
        f.db = open_index(f.dir.0.join("nested/deck.db").to_str().unwrap()).unwrap();
        assert_eq!(f.session(2)["title"], "Keep the chat together");
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), None);
        f.scan();
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), Some(id(1)));
        assert_eq!(f.db.query_row("SELECT COUNT(*) FROM session_text WHERE session_id = ?", [id(2)], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(f.session(2)["parentId"], id(1));
        assert_eq!(session_parent(&f.db, &id(3)).unwrap(), None);
        assert_eq!(session_parent(&f.db, &id(4)).unwrap(), None);
        f.append(4, &reply(block, sent));
        f.sync(4);
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), None);
        let links = chat_links(&f.db).unwrap();
        assert!(!links.parents.contains_key(&id(2)));
        assert!(links.ambiguous.iter().any(|(child, candidates)| child == &id(2) && candidates.len() == 2));
        save_link(&f.db, &id(2), Some(&id(1)), "user", &mut None).unwrap();
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), Some(id(1)));
    }

    #[test]
    fn namespaced_frugal_prompt_links_to_its_source() {
        let block = "Goal: Keep the chat together\nProject: deck\nDone: Indexed the transcript\nPending: Restore tabs\nKey context: none\nNext step: Resume the chat";
        let emitted = format!("Handing off.\n```\n/frugal\n{block}\nUsage: 160k (80%)\n```");
        let prompt = format!("<command-message>frugal:frugal</command-message>\n<command-name>/frugal:frugal</command-name>\n<command-args>{block}\nUsage: 160k (80%)\n```\n\nGo on.</command-args>");
        let quote = handoff_quote(&emitted, false);
        assert!(quote.is_some());
        assert_eq!(handoff_quote(&prompt, true), quote);
        assert_eq!(handoff_quote(&format!("/frugal:frugal\n{block}"), true), quote);
        assert_eq!(handoff_quote(&format!("/frugal\n{block}"), true), quote);
        assert_eq!(handoff_quote(&prompt.replace("frugal:frugal", "frugal"), true), quote);
        assert_eq!(handoff_quote(&prompt.replace("frugal:frugal", "other"), true), None);
        let mut f = Fixture::new();
        let reply = line(json!({"type": "assistant", "timestamp": "2026-11-05T00:01:00Z", "message": {"content": emitted}}));
        f.write(1, &(f.user("start", "2026-11-05T00:00:00Z") + &reply));
        f.write(2, &f.user(&prompt, "2026-11-05T00:02:00Z"));
        f.write(3, &f.user(&prompt, "2026-11-05T00:03:00Z"));
        f.scan();
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), Some(id(1)));
        save_link(&f.db, &id(3), None, "user", &mut None).unwrap();
        // A version 4 index stored no quote for these prompts.
        f.db.execute_batch("UPDATE sessions SET handoff_quote = NULL; PRAGMA user_version = 4").unwrap();
        f.db = open_index(f.dir.0.join("nested/deck.db").to_str().unwrap()).unwrap();
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), None);
        f.scan();
        assert_eq!(session_parent(&f.db, &id(2)).unwrap(), Some(id(1)));
        assert_eq!(f.session(2)["parentId"], id(1));
        assert_eq!(session_parent(&f.db, &id(3)).unwrap(), None);
        assert_eq!(all(&f.db, "SELECT origin FROM session_links WHERE session_id = ?", [id(3)]).unwrap()[0]["origin"], "user");
        assert_eq!(all(&f.db, "PRAGMA user_version", []).unwrap()[0]["user_version"], 7);
    }

    // indexer.check.js:181-186: 4 assertions ported.
    #[test]
    fn user_link_overrides_and_undo_restores_auto_join() {
        let f = Fixture::new();
        f.joined();
        let mut last = None;
        assert!(save_link(&f.db, &id(11), Some(&id(10)), "user", &mut last).unwrap());
        assert_eq!(f.session(11)["parentId"], id(10));
        assert!(undo_last_link(&f.db, &mut last).unwrap());
        assert_eq!(f.session(11)["parentId"], id(9));
    }

    // indexer.check.js:187-192: 4 assertions ported.
    #[test]
    fn null_parent_separates_and_undo_restores_auto_join() {
        let f = Fixture::new();
        f.joined();
        let mut last = None;
        assert!(save_link(&f.db, &id(11), None, "user", &mut last).unwrap());
        assert_eq!(f.session(11)["parentId"], Value::Null);
        assert!(undo_last_link(&f.db, &mut last).unwrap());
        assert_eq!(f.session(11)["parentId"], id(9));
    }

    // indexer.check.js:193-198: 4 assertions ported.
    #[test]
    fn cycles_and_self_links_rejected() {
        let f = Fixture::new();
        f.joined();
        let mut last = None;
        assert!(!save_link(&f.db, &id(9), Some(&id(11)), "user", &mut last).unwrap());
        assert!(!save_link(&f.db, &id(9), Some(&id(9)), "user", &mut last).unwrap());
        assert_eq!(all(&f.db, "SELECT COUNT(*) AS n FROM session_links WHERE session_id = ?", [id(9)]).unwrap()[0]["n"], 0);
        assert_eq!(f.session(11)["parentId"], id(9));
    }

    // indexer.check.js:199-209: 4 assertions ported.
    #[test]
    fn links_survive_file_restart() {
        let f = Fixture::new();
        f.joined();
        let mut last = None;
        f.write(12, &f.user("late chat", "2026-04-06T00:00:00Z"));
        f.sync(12);
        assert!(save_link(&f.db, &id(12), Some(&id(11)), "user", &mut last).unwrap());
        f.write(12, &f.user("late again", "2026-04-07T00:00:00Z"));
        f.sync(12);
        let kept = all(&f.db, "SELECT parent_id, origin FROM session_links WHERE session_id = ?", [id(12)]).unwrap();
        assert_eq!(kept[0]["parent_id"], id(11));
        assert_eq!(kept[0]["origin"], "user");
        assert_eq!(f.session(12)["parentId"], id(11));
    }

    // indexer.check.js:210-337: 97 assertions ported.
    #[test]
    fn sidebar_icon_validation_and_lifecycle() {
        assert_eq!(validate_sidebar_image("png", &[0; 16]), Err("sidebar.icon.error.format"));
        assert_eq!(validate_sidebar_image("gif", &vec![0; SIDEBAR_IMAGE_LIMIT + 1]), Err("sidebar.icon.error.size"));
        assert_eq!(validate_sidebar_image("html", b"<svg/>"), Err("sidebar.icon.error.format"));
        assert_eq!(validate_sidebar_image("svg", b"<svg-foreign/>"), Err("sidebar.icon.error.format"));
        assert_eq!(validate_sidebar_image("svg", br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#), Ok(()));
        let gif = STANDARD.decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7").unwrap();
        assert_eq!(validate_sidebar_image("gif", &gif), Ok(()));
        assert_eq!(validate_sidebar_image("gif", b"GIF89a"), Err("sidebar.icon.error.format"));
        assert_eq!(sidebar_image_ext("../other.svg"), None);

        let f = Fixture::new();
        let dir = f.dir.0.join("sidebar-icons");
        save_workspace(&f.db, Some("Other"), Some("Deck")).unwrap();
        save_group(&f.db, &id(1), Some("Deck")).unwrap();
        let valid = json!({"type": "icon", "value": "folder", "color": "blue"});
        let invalid = json!({"type": "icon", "value": "<svg/>", "color": "blue"});
        assert!(save_sidebar_icon(&f.db, &dir, "workspace", "Deck", Some(invalid), None).is_err());
        save_sidebar_icon(&f.db, &dir, "workspace", "Deck", Some(valid.clone()), None).unwrap();
        save_sidebar_icon(&f.db, &dir, "group", "Deck", Some(valid.clone()), None).unwrap();
        let upload = STANDARD.encode(&gif);
        let image = json!({"type": "image", "value": "gif", "color": "sky"});
        save_sidebar_icon(&f.db, &dir, "workspace", "Deck", Some(image), Some(&upload)).unwrap();
        let stored = f.index()["sidebarIcons"]["workspace"]["Deck"].clone();
        let file = stored["value"].as_str().unwrap();
        assert_eq!(sidebar_image_ext(file), Some("gif"));
        assert_eq!(fs::read(dir.join(file)).unwrap(), gif);
        assert!(rename_workspace(&f.db, "deck", "Deck 2").unwrap());
        assert_eq!(f.index()["sidebarIcons"]["workspace"]["Deck 2"], stored);
        assert!(delete_workspace(&f.db, "Deck 2").unwrap());
        assert_eq!(f.index()["sidebarIcons"]["workspace"], json!({}));
        assert!(rename_group(&f.db, &json!([id(1)]), "deck", "Deck 2").unwrap());
        assert_eq!(f.index()["sidebarIcons"]["group"]["Deck 2"], valid);
        assert!(delete_group(&f.db, &json!([id(1)]), "Deck 2").unwrap());
        assert_eq!(f.index()["sidebarIcons"]["group"], json!({}));
    }

    #[test]
    fn model_workspaces_user_conflicts_and_workspace_group_edits() {
        let f = Fixture::new();
        assert_eq!(f.index()["workspaces"], json!({}));
        assert_eq!(f.index()["modelWorkspaces"], 0);
        assert!(!save_workspace(&f.db, Some(""), Some("Deck")).unwrap());
        assert!(!save_workspace(&f.db, Some(&"x".repeat(501)), Some("Deck")).unwrap());
        assert!(!save_workspace(&f.db, Some("Deck"), Some(&"x".repeat(41))).unwrap());
        assert!(!save_workspace(&f.db, None, Some("Deck")).unwrap());
        assert!(!save_workspace(&f.db, Some("Deck"), None).unwrap());
        assert!(save_workspace(&f.db, Some(" Support "), Some(" Mine ")).unwrap());
        save_model_workspaces(&f.db, &json!([{"group": "support", "workspace": "Wrong"}, {"group": "Plan", "workspace": "Deck"}])).unwrap();
        assert_eq!(f.index()["workspaces"], json!({"Support": "Mine", "Plan": "Deck"}));
        assert_eq!(f.index()["modelWorkspaces"], 1);
        save_model_workspaces(&f.db, &json!([{"group": "PLAN", "workspace": "Updated"}])).unwrap();
        assert_eq!(f.index()["workspaces"]["Plan"], "Updated");
        assert!(save_workspace(&f.db, Some("plan"), Some("User")).unwrap());
        save_model_workspaces(&f.db, &json!([{"group": "Plan", "workspace": "Wrong"}])).unwrap();
        assert_eq!(f.index()["workspaces"]["plan"], "User");
        save_model_workspaces(&f.db, &json!([{"group": "Other", "workspace": "Model"}])).unwrap();
        clear_model_workspaces(&f.db).unwrap();
        assert_eq!(f.index()["workspaces"], json!({"Support": "Mine", "plan": "User"}));
        assert_eq!(f.index()["modelWorkspaces"], 0);
        assert!(save_workspace(&f.db, Some("SUPPORT"), Some("  ")).unwrap());
        assert_eq!(f.index()["workspaces"], json!({"plan": "User"}));
        assert_eq!(all(&f.db, "PRAGMA user_version", []).unwrap()[0]["user_version"], 7);
        f.write("a", &f.user("alpha", "2026-05-01T00:00:00Z"));
        f.write("b", &f.user("beta", "2026-05-02T00:00:00Z"));
        f.write("c", &f.user("gamma", "2026-05-03T00:00:00Z"));
        f.write("d", &f.user("delta", "2026-05-04T00:00:00Z"));
        for n in ["a", "b", "c", "d"] { f.sync(n); }

        assert!(save_workspace(&f.db, Some("AlphaGroup"), Some("AlphaSpace")).unwrap());
        assert!(save_organization(&f.db, &id("a"), &json!({"pinned": false, "space": "AlphaSpace", "tags": []})).unwrap());
        assert!(save_group(&f.db, &id("a"), Some("AlphaGroup")).unwrap());
        assert!(delete_workspace(&f.db, "alphaspace").unwrap());
        assert!(!all(&f.db, "SELECT id FROM sessions WHERE id = ?", [id("a")]).unwrap().is_empty());
        assert_eq!(f.session("a")["space"], Value::Null);
        assert_eq!(f.session("a")["userGroup"], "AlphaGroup");
        assert!(all(&f.db, "SELECT 1 FROM group_workspace WHERE workspace = ? COLLATE NOCASE", ["AlphaSpace"]).unwrap().is_empty());

        assert!(save_workspace(&f.db, Some("BetaGroup"), Some("OldSpace")).unwrap());
        assert!(save_organization(&f.db, &id("b"), &json!({"pinned": false, "space": "OldSpace", "tags": []})).unwrap());
        assert!(rename_workspace(&f.db, "oldspace", "NewSpace").unwrap());
        assert_eq!(f.index()["workspaces"]["BetaGroup"], "NewSpace");
        assert_eq!(f.session("b")["space"], "NewSpace");
        assert_eq!(all(&f.db, "SELECT origin FROM group_workspace WHERE name = ?", ["BetaGroup"]).unwrap()[0]["origin"], "user");

        assert!(save_workspace_parent(&f.db, "PA", "PB").unwrap());
        assert_eq!(f.index()["workspaceParents"]["PA"], "PB");
        assert!(!save_workspace_parent(&f.db, "pb", "PA").unwrap());
        assert!(!save_workspace_parent(&f.db, "PA", "pa").unwrap());
        assert!(save_workspace_parent(&f.db, "PB", "PC").unwrap());
        assert!(!save_workspace_parent(&f.db, "PC", "PA").unwrap());
        assert!(rename_workspace(&f.db, "pb", "PBx").unwrap());
        assert_eq!(f.index()["workspaceParents"], json!({"PA": "PBx", "PBx": "PC"}));
        assert!(delete_workspace(&f.db, "PBx").unwrap());
        assert_eq!(f.index()["workspaceParents"], json!({"PA": "PC"}));
        assert!(delete_workspace(&f.db, "PC").unwrap());
        assert_eq!(f.index()["workspaceParents"], json!({}));

        assert!(save_group(&f.db, &id("a"), Some("Shared")).unwrap());
        assert!(save_group(&f.db, &id("b"), Some("Shared")).unwrap());
        assert!(save_group(&f.db, &id("c"), Some("Shared")).unwrap());
        assert!(save_workspace(&f.db, Some("Shared"), Some("KeepSpace")).unwrap());
        assert!(save_organization(&f.db, &id("b"), &json!({"pinned": false, "space": "", "tags": []})).unwrap());
        assert!(save_organization(&f.db, &id("c"), &json!({"pinned": true, "space": "OtherSpace", "tags": ["keep"]})).unwrap());
        assert!(delete_group(&f.db, &json!([id("a"), id("b"), id("c")]), "Shared").unwrap());
        assert_eq!(f.session("a")["space"], "KeepSpace");
        assert_eq!(f.session("b")["space"], "KeepSpace");
        assert_eq!(f.session("c")["space"], "OtherSpace");
        assert_eq!(f.session("c")["pinned"], true);
        assert_eq!(f.session("c")["tags"], json!(["keep"]));
        assert_eq!(f.session("a")["topic"], Value::Null);
        assert_eq!(f.session("a")["userGroup"], Value::Null);
        assert_eq!(f.session("a")["noGroup"], true);
        save_automatic(&f.db, &json!([{"id": id("a"), "topic": "AutoTopic", "title": null}])).unwrap();
        assert_eq!(f.session("a")["topic"], Value::Null);
        assert_eq!(f.session("a")["userGroup"], Value::Null);
        assert!(all(&f.db, "SELECT 1 FROM group_workspace WHERE name = ?", ["Shared"]).unwrap().is_empty());

        assert!(save_group(&f.db, &id("d"), Some("NoWs")).unwrap());
        assert_eq!(f.session("d")["space"], Value::Null);
        assert!(delete_group(&f.db, &json!([id("d")]), "NoWs").unwrap());
        assert_eq!(f.session("d")["space"], Value::Null);
        assert_eq!(f.session("d")["userGroup"], Value::Null);
        assert_eq!(f.session("d")["noGroup"], true);

        assert!(save_group(&f.db, &id("a"), Some("FromName")).unwrap());
        assert!(save_workspace(&f.db, Some("FromName"), Some("Ws1")).unwrap());
        assert!(rename_group(&f.db, &json!([id("a")]), "FromName", "ToName").unwrap());
        assert_eq!(f.session("a")["userGroup"], "ToName");
        assert_eq!(f.index()["workspaces"]["ToName"], "Ws1");
        assert!(f.index()["workspaces"].get("FromName").is_none());

        assert!(save_group(&f.db, &id("b"), Some("Source")).unwrap());
        assert!(save_workspace(&f.db, Some("Source"), Some("WsSource")).unwrap());
        assert!(save_workspace(&f.db, Some("Target"), Some("WsTarget")).unwrap());
        assert!(rename_group(&f.db, &json!([id("b")]), "Source", "Target").unwrap());
        assert_eq!(f.session("b")["userGroup"], "Target");
        assert_eq!(f.index()["workspaces"]["Target"], "WsTarget");
        assert!(f.index()["workspaces"].get("Source").is_none());

        assert!(save_group(&f.db, &id("c"), Some("mixed")).unwrap());
        assert!(save_workspace(&f.db, Some("mixed"), Some("WsCase")).unwrap());
        assert!(rename_group(&f.db, &json!([id("c")]), "mixed", "Mixed").unwrap());
        assert_eq!(f.session("c")["userGroup"], "Mixed");
        assert_eq!(f.index()["workspaces"]["Mixed"], "WsCase");
        assert_eq!(all(&f.db, "SELECT name FROM group_workspace WHERE name = ?", ["mixed"]).unwrap()[0]["name"], "Mixed");
        let gw = || all(&f.db, "SELECT name, workspace, origin FROM group_workspace ORDER BY name", []).unwrap();
        let sg = || all(&f.db, "SELECT session_id, name FROM session_group ORDER BY session_id", []).unwrap();
        let so = || all(&f.db, "SELECT session_id, pinned, space, tags FROM session_org ORDER BY session_id", []).unwrap();
        let snap = (gw(), sg(), so());
        assert!(!rename_group(&f.db, &json!([]), "ToName", "Other").unwrap());
        assert!(!rename_group(&f.db, &json!(["not-a-uuid"]), "ToName", "Other").unwrap());
        assert!(!rename_group(&f.db, &json!([id("a"), "not-a-uuid"]), "ToName", "Other").unwrap());
        assert!(!rename_group(&f.db, &json!([id("a"), 1]), "ToName", "Other").unwrap());
        assert!(!delete_group(&f.db, &json!([]), "ToName").unwrap());
        assert!(!delete_group(&f.db, &json!(["not-a-uuid"]), "ToName").unwrap());
        assert!(!delete_group(&f.db, &json!([id("a"), "x"]), "ToName").unwrap());
        assert_eq!(gw(), snap.0);
        assert_eq!(sg(), snap.1);
        assert_eq!(so(), snap.2);
    }

    // indexer.check.js:338-352: 1 assertions ported.
    #[test]
    fn linked_transcript_stays_incremental() {
        let f = Fixture::new();
        f.write(1, &f.user("first", "2026-01-01T00:00:00Z"));
        f.sync(1);
        let other = f.dir.0.join("other/p");
        fs::create_dir_all(&other).unwrap();
        let link = other.join(format!("{}.jsonl", id(1))).to_string_lossy().into_owned();
        fs::hard_link(f.file(1), &link).unwrap();
        let block = "/frugal code\nGoal: Ship it\nNext step: Test";
        f.append(1, &line(json!({"type": "assistant", "timestamp": "2026-01-02T00:00:00Z",
            "message": {"stop_reason": "end_turn", "content": [{"type": "text", "text": format!("Next:\n```\n{block}\n```")}]}})));
        let mut live = Vec::new();
        assert!(sync_file(&f.db, &link, Some(&mut live)).unwrap());
        assert!(live.iter().any(|h| h["prompt"] == block));
        assert_eq!(f.row(1)["file"], f.file(1));
        assert!(!f.sync(1));
        scan(&f.db, &[f.dir.0.join("other").to_string_lossy().into_owned(), f.dir.0.join("projects").to_string_lossy().into_owned()], |_, _| {}).unwrap();
        assert_eq!(f.row(1)["file"], f.file(1));

        // A separate file with the same session id is rebuilt without replaying its handoffs.
        fs::remove_file(&link).unwrap();
        fs::copy(f.file(1), &link).unwrap();
        live.clear();
        sync_file(&f.db, &link, Some(&mut live)).unwrap();
        assert!(live.is_empty());
        assert_eq!(f.row(1)["file"], link);
    }

    #[test]
    fn live_end_turn_reports_prompt_and_context() {
        let f = Fixture::new();
        let file = f.dir.0.join("projects/p/00000000-0000-4000-8000-0000000000aa.jsonl");
        let file = file.to_str().unwrap();
        let reply = |stop, text| line(json!({"type": "assistant", "cwd": f.cwd, "timestamp": "2026-05-01T00:00:00Z",
            "message": {"stop_reason": stop, "usage": {"input_tokens": 5, "cache_read_input_tokens": 160000}, "content": [{"type": "text", "text": text}]}}));
        let block = "/frugal code\nGoal: Ship it\nNext step: Test";
        fs::write(file, f.user("go", "2026-05-01T00:00:00Z") + &reply("end_turn", block)).unwrap();
        sync_file(&f.db, file, None).unwrap();
        let mut live = Vec::new();
        fs::OpenOptions::new().append(true).open(file).unwrap().write_all(
            (reply("tool_use", block) + &reply("end_turn", "no block") + &reply("end_turn", &format!("Done.\n{block}"))).as_bytes()).unwrap();
        sync_file(&f.db, file, Some(&mut live)).unwrap();
        let id = "00000000-0000-4000-8000-0000000000aa";
        assert_eq!(live, vec![json!({"id": id, "prompt": null}), json!({"id": id, "prompt": null}), json!({"id": id, "prompt": block, "tokens": 160005})]);
    }

    const PLAIN: &str = "Goal: Ship the deck\nDone: indexed sessions\nPending: link chats to roots";
    const AT: &str = "2026-02-01T00:00:00Z";
    fn emission(session_id: &str, hash: &str, goal: &str, at: &str) -> Value {
        json!({"session_id": session_id, "hash": hash, "goal": goal, "at": at})
    }
    fn origin(emissions: &[Value]) -> PickOrigin { pick_origin("now", &json!("h1"), &json!("g1"), AT, emissions) }
    fn picked(parent: Option<&str>, candidates: &[&str]) -> PickOrigin {
        PickOrigin { parent: parent.map(str::to_owned), candidates: candidates.iter().map(|s| (*s).to_owned()).collect() }
    }

    // handoff.check.js:4-7: 2 assertions ported.
    #[test]
    fn non_text_is_not_handoff() {
        let _dir = TempDir::new();
        assert_eq!(handoff_block(&Value::Null), None);
        assert_eq!(handoff_block(&json!(42)), None);
    }

    // handoff.check.js:8-13: 2 assertions ported.
    #[test]
    fn fenced_handoff_with_frugal_line() {
        let _dir = TempDir::new();
        let fenced = ["Opening words.", "<command-name>/frugal</command-name>", "```", "Goal: Ship the deck", "Done: indexed sessions", "Pending: link chats to roots", "```", "coda"].join("\n");
        assert_eq!(handoff_block(&json!(fenced)), handoff_block(&json!(PLAIN)));
        assert_eq!(handoff_block(&json!(PLAIN)).unwrap().goal, "Ship the deck");
    }

    // handoff.check.js:14-16: 1 assertions ported.
    #[test]
    fn pasted_content_cuts_following_words() {
        let _dir = TempDir::new();
        assert_eq!(handoff_block(&json!(format!("<pasted_content>\n{PLAIN}</pasted_content>\nand honestly the tests too"))), handoff_block(&json!(PLAIN)));
    }

    // handoff.check.js:17-19: 1 assertions ported.
    #[test]
    fn command_args_closes_on_last_line() {
        let _dir = TempDir::new();
        assert_eq!(handoff_block(&json!("<command-args>\n".to_owned() + &PLAIN.replace("link chats to roots", "link chats to roots</command-args>"))).unwrap().hash, handoff_block(&json!(PLAIN)).unwrap().hash);
    }

    #[test]
    fn done_label_may_carry_a_note() {
        assert!(handoff_block(&json!(PLAIN.replace("Done:", "Done (uncommitted, built):"))).is_some());
        assert_eq!(handoff_block(&json!(PLAIN.replace("Done:", "Done later"))), None);
    }

    // handoff.check.js:20-22: 1 assertions ported.
    #[test]
    fn crlf_handoff_survives() {
        let _dir = TempDir::new();
        assert_eq!(handoff_block(&json!(PLAIN.replace('\n', "\r\n"))), handoff_block(&json!(PLAIN)));
    }

    // handoff.check.js:23-28: 2 assertions ported.
    #[test]
    fn usage_lines_do_not_change_hash() {
        let _dir = TempDir::new();
        let with_usage = ["Goal: Ship the deck", "Usage: 12 tokens", "Done: indexed sessions", "Pending: link chats to roots"].join("\n");
        let other_usage = ["Goal: Ship the deck", "Done: indexed sessions", "Usage: 40 tokens", "Pending: link chats to roots", "Usage: more"].join("\n");
        assert_eq!(handoff_block(&json!(with_usage)).unwrap().hash, handoff_block(&json!(PLAIN)).unwrap().hash);
        assert_eq!(handoff_block(&json!(other_usage)).unwrap().hash, handoff_block(&json!(PLAIN)).unwrap().hash);
    }

    // handoff.check.js:29-31: 1 assertions ported.
    #[test]
    fn whitespace_and_indentation_do_not_change_hash() {
        let _dir = TempDir::new();
        assert_eq!(handoff_block(&json!(["  Goal:   Ship   the deck ", "\tDone:\t indexed sessions", "\t Pending: link chats to roots"].join("\n"))).unwrap().hash, handoff_block(&json!(PLAIN)).unwrap().hash);
    }

    // handoff.check.js:32-39: 2 assertions ported.
    #[test]
    fn done_and_pending_both_required() {
        let _dir = TempDir::new();
        assert_eq!(handoff_block(&json!(PLAIN.replace("Pending: link chats to roots", "Later: link chats to roots"))), None);
        assert_eq!(handoff_block(&json!("Goal: Ship the deck")), None);
    }

    // handoff.check.js:40-42: 1 assertions ported.
    #[test]
    fn unique_exact_emitter_is_parent() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "zz", "g1", "2026-01-09T00:00:00Z"), emission("b", "h1", "g1", "2026-01-10T00:00:00Z")]), picked(Some("b"), &[]));
    }

    // handoff.check.js:43-45: 1 assertions ported.
    #[test]
    fn exact_beats_goal_match() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "h1", "g1", "2026-01-05T00:00:00Z"), emission("b", "zz", "g1", "2026-01-09T00:00:00Z")]), picked(Some("a"), &[]));
    }

    // handoff.check.js:46-48: 1 assertions ported.
    #[test]
    fn goal_match_when_no_hash_matches() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "zz", "g1", "2026-01-10T00:00:00Z")]), picked(Some("a"), &[]));
    }

    // handoff.check.js:49-51: 1 assertions ported.
    #[test]
    fn future_and_self_emissions_ignored() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "h1", "g1", AT), emission("now", "h1", "g1", "2026-01-01T00:00:00Z")]), picked(None, &[]));
    }

    // handoff.check.js:52-54: 1 assertions ported.
    #[test]
    fn latest_goal_match_wins() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "zz", "g1", "2026-01-02T00:00:00Z"), emission("b", "zz", "g1", "2026-01-08T00:00:00Z")]), picked(Some("b"), &[]));
    }

    // handoff.check.js:55-57: 1 assertions ported.
    #[test]
    fn tied_matches_are_ambiguous() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "zz", "g1", "2026-01-08T00:00:00Z"), emission("b", "zz", "g1", "2026-01-08T00:00:00Z")]), picked(None, &["a", "b"]));
    }

    // handoff.check.js:58-61: 2 assertions ported.
    #[test]
    fn no_origin_pool() {
        let _dir = TempDir::new();
        assert_eq!(origin(&[emission("a", "h1", "g1", "2026-03-01T00:00:00Z")]), picked(None, &[]));
        assert_eq!(origin(&[]), picked(None, &[]));
    }

    // handoff.check.js:62-68: 5 assertions ported.
    #[test]
    fn next_block_through_fence_without_usage() {
        let _dir = TempDir::new();
        let reply = ["Done for now.", "```", "/frugal code", "Goal: Ship handoff", "Done:", "- indexer", "Pending:", "- UI", "Next step: Wire the bar", "Usage: 160k (80%)", "```", "Bye"].join("\r\n");
        assert_eq!(next_block(&json!(reply)).as_deref(), Some("/frugal code\nGoal: Ship handoff\nDone:\n- indexer\nPending:\n- UI\nNext step: Wire the bar"));
        assert_eq!(next_block(&json!(reply.replace("Next step: Wire the bar", ""))), None);
        assert_eq!(next_block(&json!(reply.replace("/frugal code", "frugal code"))), None);
        assert_eq!(next_block(&json!(reply.replace("/frugal code", "/frugality"))), None);
        assert_eq!(next_block(&Value::Null), None);
    }

    // handoff.check.js:69-75: 3 assertions ported.
    #[test]
    fn unfenced_last_frugal_wins_and_context_tokens() {
        let _dir = TempDir::new();
        assert_eq!(next_block(&json!("Run /frugal first.\n/frugal\nGoal: g\nNext step: n")).as_deref(), Some("/frugal\nGoal: g\nNext step: n"));
        assert_eq!(context_tokens(&json!({"input_tokens": 3, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 150000, "output_tokens": 900})), 150103);
        assert_eq!(context_tokens(&Value::Null), 0);
    }

    #[test]
    fn sha1_node_vectors() {
        let _dir = TempDir::new();
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex(&vec![b'a'; 1000]), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn parsing_regressions_match_node() {
        let _dir = TempDir::new();
        assert_eq!(prompt_title(&json!("<x>Hello</x> <> <open")).as_deref(), Some("Hello <> <open"));
        assert_eq!(prompt_title(&json!("before\n Goal: indented\nDone: x")).as_deref(), Some("before Goal: indented Done: x"));
        assert_eq!(prompt_title(&json!("Goal:\n  Next line")).as_deref(), Some("Next line"));
        assert_eq!(prompt_title(&json!("Goal: <b>keep</b>")).as_deref(), Some("<b>keep</b>"));
        assert_eq!(prompt_title(&json!("<command-name>/x</command-name><command-args><b>keep</b></command-args>")).as_deref(), Some("/x <b>keep</b>"));
        assert_eq!(prompt_title(&json!("Goal:   \n")), None);
        assert_eq!(prompt_title(&json!("\u{feff} a \u{feff} b\u{85}c")).as_deref(), Some("a b\u{85}c"));
        assert_eq!(next_block(&json!("/frugal_more\nGoal: x\nNext step: y")), None);
        assert_eq!(next_block(&json!("/frugal\u{e9}\nGoal: x\nNext step: y")).as_deref(), Some("/frugal\u{e9}\nGoal: x\nNext step: y"));
        assert_eq!(handoff_block(&json!("Goal:Goal: x\nDone:\nPending:")), Some(HandoffBlock {
            hash: "58448cc8ed6355ea3c991d70ec09a00931b1a4ff".to_owned(), goal: "Goal: x".to_owned()
        }));
        assert_eq!(context_tokens(&json!({"input_tokens": 0.25, "cache_creation_input_tokens": 1.5, "cache_read_input_tokens": "3"})), json!(1.75));
        assert_eq!(clean_organization(&json!({"pinned": true, "space": "  ", "tags": [" a ", "#a", "A", "# b", "##", "B"]})),
            Some(json!({"pinned": true, "space": null, "tags": ["A", " b", "B"]})));
        assert_eq!(origin(&[emission("z", "h1", "g1", "2026-01-08T00:00:00Z"), emission("a", "h1", "g1", "2026-01-08T00:00:00Z"),
            emission("z", "h1", "g1", "2026-01-08T00:00:00Z")]), picked(None, &["z", "a"]));
        assert_eq!(prompt_title(&json!("\u{1f600}".repeat(61))).unwrap(), "\u{1f600}".repeat(60));
    }

    #[test]
    fn listing_shape_truthiness_and_ambiguity_regressions() {
        let f = Fixture::new();
        f.write(1, &f.user("original", "2026-01-01T00:00:00Z"));
        f.sync(1);
        assert_eq!(f.index(), json!({"sidebarIcons": {"workspace": {}, "group": {}}, "workspaces": {}, "workspaceParents": {}, "modelWorkspaces": 0, "ambiguous": [], "modelJoins": 0,
            "sessions": [{"id": id(1), "file": f.file(1), "cwd": f.cwd, "title": "original", "lastAt": "2026-01-01T00:00:00Z",
                "startedAt": "2026-01-01T00:00:00Z", "turns": 1, "missing": false, "pinned": false, "space": null, "tags": [], "topic": null,
                "userGroup": null, "noGroup": false, "autoTitle": null, "customTitle": null, "aiTitle": null, "firstPrompt": "original", "summary": null, "codeTitle": "original",
                "archivedAt": null, "archived": false, "stored": false, "deck": false, "parentId": null, "chatId": id(1)}]}));
        for value in [Value::Null, json!(false), json!(0), json!("")] {
            f.append(1, &f.user_extra("count", "2026-01-02T00:00:00Z", json!({"toolUseResult": value, "isMeta": value, "isSidechain": value})));
        }
        f.append(1, &f.user_extra("skip", "2026-01-03T00:00:00Z", json!({"isSidechain": "yes"})));
        f.append(1, &f.user_extra("skip", "2026-01-03T00:00:00Z", json!({"isMeta": []})));
        f.sync(1);
        assert_eq!(f.row(1)["turns"], 5);
        f.joined();
        f.write(8, &fs::read_to_string(f.file(9)).unwrap());
        f.sync(8);
        let info = |n| { let s = f.session(n); json!({"id": s["id"], "title": s["title"], "cwd": s["cwd"], "lastAt": s["lastAt"]}) };
        let ambiguous = f.index()["ambiguous"].clone();
        let child = ambiguous.as_array().unwrap().iter().find(|s| s["id"] == id(10)).unwrap();
        assert_eq!(child, &json!({"id": id(10), "title": "Fix the deck", "cwd": f.cwd, "lastAt": "2026-04-03T00:00:00.000Z", "candidates": [info(9), info(8)]}));
        assert_eq!(f.session(10)["parentId"], Value::Null);
        assert_eq!(f.session(10)["chatId"], id(10));
        f.db.execute("UPDATE sessions SET entrypoint = 'sdk-cli' WHERE id = ?", [id(8)]).unwrap();
        assert_eq!(f.session(10)["parentId"], id(9));
        assert_eq!(f.index()["ambiguous"], json!([]));
        let mut last = None;
        save_link(&f.db, &id(10), None, "user", &mut last).unwrap();
        assert_eq!(f.session(10)["parentId"], Value::Null);
        assert_eq!(folder_key(&f.dir.0.join("projects/../")), folder_key(&f.dir.0));
        assert_eq!(folder_key(&std::env::temp_dir().join(".")), folder_key(&std::env::temp_dir()));
    }

    #[test]
    fn failed_writes_roll_back_and_errors_surface() {
        let f = Fixture::new();
        f.short();
        save_group(&f.db, &id(1), Some("Group")).unwrap();
        save_workspace(&f.db, Some("Group"), Some("Old")).unwrap();
        save_organization(&f.db, &id(1), &json!({"pinned": true, "space": "Old", "tags": ["keep"]})).unwrap();
        save_workspace_parent(&f.db, "Old", "Parent").unwrap();
        let before = f.index();
        f.db.execute_batch("CREATE TEMP TRIGGER fail_rename BEFORE UPDATE ON workspace_parent BEGIN SELECT RAISE(ABORT, 'rename blocked'); END").unwrap();
        assert!(rename_workspace(&f.db, "Old", "New").unwrap_err().to_string().contains("rename blocked"));
        assert_eq!(f.index(), before);
        assert!(f.db.is_autocommit());
        f.db.execute_batch("DROP TRIGGER fail_rename; CREATE TEMP TRIGGER fail_place BEFORE INSERT ON session_org BEGIN SELECT RAISE(ABORT, 'place blocked'); END").unwrap();
        assert!(delete_group(&f.db, &json!([id(1)]), "Group").unwrap_err().to_string().contains("place blocked"));
        assert_eq!(f.index(), before);
        assert!(f.db.is_autocommit());
        f.db.execute_batch("DROP TRIGGER fail_place").unwrap();
        assert!(save_automatic(&f.db, &json!([{"id": id(1), "topic": "would change", "title": null}, {"id": true, "topic": "bad", "title": null}])).is_err());
        assert_eq!(f.index(), before);
        assert!(f.db.is_autocommit());
        assert!(sync_file(&f.db, &f.file("missing"), None).is_err());
        assert_eq!(f.index(), before);
        f.db.execute("UPDATE session_org SET tags = 'not JSON' WHERE session_id = ?", [id(1)]).unwrap();
        assert!(list_index(&f.db).is_err());
    }

    #[test]
    fn chunk_boundaries_and_scan_batches() {
        let f = Fixture::new();
        let file = f.dir.0.join("chunks");
        fs::write(&file, "x".repeat(CHUNK - 1) + "\u{e9}\npartial").unwrap();
        let mut lines = Vec::new();
        let open = |at| { let mut reader = fs::File::open(&file).unwrap(); reader.seek(SeekFrom::Start(at)).unwrap(); reader };
        let offset = read_lines(open(0), 0, |line| lines.push(line.to_owned())).unwrap();
        assert_eq!(offset, CHUNK as u64 + 2);
        assert_eq!(lines, vec!["x".repeat(CHUNK - 1) + "\u{e9}"]);
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b" done\n").unwrap();
        lines.clear();
        assert_eq!(read_lines(open(offset), offset, |line| lines.push(line.to_owned())).unwrap(), fs::metadata(&file).unwrap().len());
        assert_eq!(lines, vec!["partial done"]);
        for n in 0..=BATCH { f.write(n, &f.user("batch", "2026-01-01T00:00:00Z")); }
        let root = f.dir.0.join("projects").to_string_lossy().into_owned();
        let nested = f.dir.0.join("projects/p/subagents");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("ignored.jsonl"), f.user("ignored", "2026-01-01T00:00:00Z")).unwrap();
        fs::write(f.dir.0.join("projects/ignored.jsonl"), f.user("ignored", "2026-01-01T00:00:00Z")).unwrap();
        let mut batches = Vec::new();
        scan(&f.db, &[root.clone(), root.clone()], |done, total| batches.push((done, total))).unwrap();
        assert_eq!(batches, vec![(0, BATCH + 1), (BATCH, BATCH + 1), (BATCH + 1, BATCH + 1)]);
        assert_eq!(all(&f.db, "SELECT id, file FROM sessions", []).unwrap().len(), BATCH + 1);
        assert_eq!(f.row(0)["turns"], 1);
        batches.clear();
        scan(&f.db, &[root], |done, total| batches.push((done, total))).unwrap();
        assert_eq!(batches, vec![(0, BATCH + 1), (BATCH, BATCH + 1), (BATCH + 1, BATCH + 1)]);
    }

    #[test]
    fn startup_skips_unchanged_files_but_indexes_same_size_rewrites() {
        let f = Fixture::new();
        let at = "2026-11-05T00:00:00Z";
        f.write(1, &f.user("first", at));
        let root = f.dir.0.join("projects").to_string_lossy().into_owned();
        assert!(scan(&f.db, std::slice::from_ref(&root), |_, _| {}).unwrap());
        assert!(!scan(&f.db, std::slice::from_ref(&root), |_, _| {}).unwrap());
        f.write(1, &f.user("later", at));
        let file = fs::OpenOptions::new().write(true).open(f.file(1)).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(2)).unwrap();
        assert!(scan(&f.db, std::slice::from_ref(&root), |_, _| {}).unwrap());
        assert_eq!(f.session(1)["title"], "later");
        assert!(search_text(&f.db, "first").unwrap().is_empty());
        assert!(!scan(&f.db, &[root], |_, _| {}).unwrap());
    }

    #[test]
    fn sidebar_age_keeps_full_chains_and_open_or_organized_chats() {
        let known = json!({"sessions": [
            {"id":"recent", "chatId":"chain", "lastAt":"2026-11-29"},
            {"id":"chain", "chatId":"chain", "lastAt":"2026-11-11"},
            {"id":"pinned", "chatId":"pinned", "lastAt":"2026-11-11", "pinned":true},
            {"id":"open", "chatId":"open", "lastAt":"2026-11-11"},
            {"id":"spaced", "chatId":"spaced", "lastAt":"2026-11-11", "space":"Work"},
            {"id":"tagged", "chatId":"tagged", "lastAt":"2026-11-11", "tags":["ref"]},
            {"id":"grouped", "chatId":"grouped", "lastAt":"2026-11-11", "userGroup":"Kuraka"},
            {"id":"older", "chatId":"older", "lastAt":"2026-11-11"}
        ]});
        let ids = |since| {
            sidebar(&known, since, |id| id == "open")["sessions"].as_array().unwrap().iter().map(|s| s["id"].clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(Some("2026-11-24")), ["recent", "chain", "pinned", "open", "spaced", "tagged", "grouped"]);
        assert_eq!(ids(None), ["recent", "chain", "pinned", "open", "spaced", "tagged", "grouped", "older"]);
    }

    #[test]
    fn sidebar_caps_spare_chats_with_a_topic() {
        let loose = (0..SIDEBAR_LIMIT + 10).map(|i| json!({"id": format!("l{i}"), "chatId": format!("l{i}"), "lastAt": "2026-11-29"}));
        let topic = (0..PER_GROUP + 5).map(|i| json!({"id": format!("t{i}"), "chatId": format!("t{i}"), "lastAt": "2026-11-11", "topic": "Kuraka", "cwd": "C:\\k"}));
        let known = json!({"sessions": loose.chain(topic).collect::<Vec<_>>()});
        let ids: Vec<String> = sidebar(&known, None, |_| false)["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids.iter().filter(|id| id.starts_with('t')).count(), PER_GROUP + 5, "every chat of a topic lists");
        assert_eq!(ids.iter().filter(|id| id.starts_with('l')).count(), SIDEBAR_LIMIT, "chats without a topic stay capped");
    }

    #[test]
    fn migration_reindexes_sessions_preserving_user_tables() {
        let f = Fixture::new();
        f.short();
        save_organization(&f.db, &id(1), &json!({"pinned": true, "space": "Work", "tags": ["keep"]})).unwrap();
        save_workspace(&f.db, Some("Manual"), Some("Work")).unwrap();
        save_workspace_parent(&f.db, "Work", "Root").unwrap();
        let mut last = None;
        save_link(&f.db, &id(1), None, "user", &mut last).unwrap();
        f.db.execute_batch("DROP TABLE sessions; CREATE TABLE sessions (id TEXT PRIMARY KEY); INSERT INTO sessions VALUES ('legacy'); PRAGMA user_version = 0").unwrap();
        let file = f.dir.0.join("nested/deck.db");
        f.db.close().unwrap();
        let db = open_index(file.to_str().unwrap()).unwrap();
        assert!(all(&db, "SELECT id, file FROM sessions", []).unwrap().is_empty());
        assert_eq!(all(&db, "PRAGMA user_version", []).unwrap()[0]["user_version"], 7);
        assert_eq!(all(&db, "SELECT session_id, pinned, space, tags FROM session_org", []).unwrap(),
            vec![json!({"session_id": id(1), "pinned": 1, "space": "Work", "tags": "[\"keep\"]"})]);
        assert_eq!(all(&db, "SELECT session_id, name FROM session_group", []).unwrap(), vec![json!({"session_id": id(1), "name": "Manual"})]);
        assert_eq!(all(&db, "SELECT session_id, parent_id FROM session_links", []).unwrap(), vec![json!({"session_id": id(1), "parent_id": null})]);
        assert_eq!(list_index(&db).unwrap()["workspaces"], json!({"Manual": "Work"}));
        assert_eq!(list_index(&db).unwrap()["workspaceParents"], json!({"Work": "Root"}));
        db.close().unwrap();
    }

    #[test]
    fn undo_is_independent_and_restores_previous_override() {
        let f = Fixture::new();
        let other = Fixture::new();
        f.joined();
        other.joined();
        let (mut last, mut other_last) = (None, None);
        assert!(!undo_last_link(&f.db, &mut last).unwrap());
        save_link(&f.db, &id(11), None, "model", &mut last).unwrap();
        save_link(&f.db, &id(11), Some(&id(10)), "user", &mut last).unwrap();
        save_link(&other.db, &id(10), None, "user", &mut other_last).unwrap();
        assert!(undo_last_link(&f.db, &mut last).unwrap());
        assert_eq!(f.session(11)["parentId"], Value::Null);
        assert_eq!(f.index()["modelJoins"], 1);
        assert_eq!(other.session(10)["parentId"], Value::Null);
        assert!(!undo_last_link(&f.db, &mut last).unwrap());
        assert!(undo_last_link(&other.db, &mut other_last).unwrap());
        assert_eq!(other.session(10)["parentId"], id(9));
        clear_model_links(&f.db).unwrap();
        assert_eq!(f.session(11)["parentId"], id(9));
        assert_eq!(f.index()["modelJoins"], 0);
    }
    #[test]
    fn sidebar_keeps_newest_organized_live_and_whole_chats() {
        let mut sessions: Vec<Value> = (0..530).map(|i| {
            let group = if i < 500 { "x" } else { "y" };
            json!({"id": format!("s{i}"), "chatId": format!("s{i}"), "topic": if i < 500 { json!(group) } else { Value::Null }, "cwd": group, "pinned": false, "space": null, "tags": []})
        }).collect();
        sessions[525]["pinned"] = json!(true);
        sessions[526]["tags"] = json!(["t"]);
        sessions[528]["chatId"] = json!("s500");
        sessions[510]["chatId"] = json!("s529");
        let out = sidebar(&json!({"indexing": false, "sessions": sessions}), None, |id| id == "s527");
        let ids: Vec<&str> = out["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
        let dropped = ["s520", "s521", "s522", "s523", "s524"];
        assert_eq!(ids.len(), 525);
        assert!(dropped.iter().all(|id| !ids.contains(id)));
        assert_eq!(out["indexing"], false);
    }

    #[test]
    fn archive_copy_keeps_deleted_transcripts_and_archived_leave_the_sidebar() {
        let f = Fixture::new();
        let home = &f.dir.0;
        let roots = [home.join("projects"), archive::mirror(home, &home.join("projects")).unwrap()].map(|r| r.to_string_lossy().into_owned());
        f.write(1, &f.user("hello", "2026-01-01T00:00:00Z"));
        scan(&f.db, &roots, |_, _| {}).unwrap();
        let live = f.session(1);
        assert_eq!(live["stored"], false);
        assert!(archive::copy(home, Path::new(&f.file(1)), Duration::ZERO).unwrap());
        fs::remove_file(f.file(1)).unwrap();
        scan(&f.db, &roots, |_, _| {}).unwrap();
        let stored = f.session(1);
        assert_eq!((&stored["stored"], &stored["title"], &stored["lastAt"]), (&json!(true), &live["title"], &live["lastAt"]));
        archive::restore(home, Path::new(stored["file"].as_str().unwrap())).unwrap();
        f.append(1, &f.user("again", "2026-01-02T00:00:00Z"));
        scan(&f.db, &roots, |_, _| {}).unwrap();
        let back = f.session(1);
        assert_eq!((&back["stored"], &back["lastAt"]), (&json!(false), &json!("2026-01-02T00:00:00Z")));
        assert_eq!(Path::new(back["file"].as_str().unwrap()), Path::new(&f.file(1)));
        assert!(save_archived(&f.db, &json!([id(1)]), true).unwrap());
        assert_eq!(f.session(1)["archived"], true);
        assert!(sidebar(&f.index(), None, |_| false)["sessions"].as_array().unwrap().is_empty());
        assert_eq!(sidebar(&f.index(), None, |s| s == id(1))["sessions"].as_array().unwrap().len(), 1, "open stays");
        assert!(save_archived(&f.db, &json!([id(1)]), false).unwrap());
        assert_eq!(f.session(1)["archived"], false);
        assert!(!save_archived(&f.db, &json!(["x"]), true).unwrap());
        f.write(2, &f.user_extra("gone", "2026-01-03T00:00:00Z", json!({"cwd": Path::new(&f.cwd).join("deck-test-removed-worktree")})));
        f.sync(2);
        assert!(f.listed().contains(&json!(id(2))), "a removed folder still lists");
        assert_eq!(f.session(2)["missing"], true);
        assert_eq!(f.session(1)["missing"], false);
        assert!(archivable(&f.db).unwrap().contains(&f.file(2)), "still copied");
    }

    #[test]
    fn workspaces_follow_space_topic_then_folder_and_parents() {
        let index = json!({"workspaces": {"Plan": "Deck", r"c:\work": "Folder"}, "workspaceParents": {"deck": "Root", "ROOT": "Top", "loop": "Loop"}});
        assert_eq!(workspaces_of(&index, &Value::Null, Some("plan"), r"C:\Work"), ["Deck", "Root", "Top"]);
        assert_eq!(workspaces_of(&index, &Value::Null, Some("other"), r"C:\Work"), ["Folder"]);
        assert_eq!(workspaces_of(&index, &Value::Null, None, r"C:\Work"), ["Folder"]);
        assert_eq!(workspaces_of(&index, &json!("Own"), Some("plan"), r"C:\Work"), ["Own"]);
        assert!(workspaces_of(&index, &json!(""), Some("plan"), r"C:\Work").is_empty(), "an empty space is not null");
        assert_eq!(workspaces_of(&index, &json!("loop"), None, "x").len(), 50, "a parent cycle stops at 50");
    }

    #[test]
    fn chat_place_reads_every_session_of_the_chat() {
        let index = json!({"sessions": [
            {"id": "new", "chatId": "c", "topic": null, "userGroup": null, "space": null},
            {"id": "old", "chatId": "c", "topic": "Auto", "userGroup": null, "space": "Work"},
            {"id": "first", "chatId": "c", "topic": "Auto", "userGroup": "Mine", "space": null},
            {"id": "other", "chatId": "o", "topic": "Else", "userGroup": null, "space": null},
        ]});
        assert_eq!(chat_place(&index, "new"), (Some("Mine".into()), json!("Work")));
        assert_eq!(chat_place(&index, "other"), (Some("Else".into()), Value::Null));
        assert_eq!(chat_place(&index, "missing"), (None, Value::Null));
    }

    #[test]
    fn message_search_needs_every_word_and_forgets_removed_sessions() {
        let f = Fixture::new();
        let root = f.dir.0.join("projects").to_string_lossy().into_owned();
        let reply = line(json!({"type": "assistant", "timestamp": "2026-01-01T00:00:01Z", "message": {"content": [{"type": "text", "text": "Refreshed the Windows icon cache"}, {"type": "tool_use", "name": "secretword"}]}}));
        f.write(1, &format!("{}{reply}", f.user("El ícono de la barra está mal", "2026-01-01T00:00:00Z")));
        f.write(2, &f.user_extra("icono secretword", "2026-01-01T00:00:00Z", json!({"isMeta": true})));
        scan(&f.db, &[root.clone()], |_, _| {}).unwrap();
        let find = |query: &str| { let mut ids = search_text(&f.db, query).unwrap(); ids.sort(); ids };
        assert_eq!(find("ICONO barra"), [id(1)]);
        assert_eq!(find("icon cach"), [id(1)], "words from different messages, as prefixes");
        assert!(find("secretword").is_empty(), "tool calls and meta lines are not indexed");
        assert!(find("icono nada").is_empty());
        assert!(find("\" a -").is_empty(), "no searchable word finds nothing");
        assert_eq!(excerpt(&f.db, &id(1), &["nada".into(), "cache".into()]).unwrap().as_deref(), Some("Refreshed the Windows icon cache"));
        assert_eq!(excerpt(&f.db, &id(2), &["cache".into()]).unwrap(), None);
        f.append(1, &f.user("windows otra vez", "2026-01-02T00:00:00Z"));
        scan(&f.db, &[root.clone()], |_, _| {}).unwrap();
        assert_eq!(find("otra icono"), [id(1)], "appended lines join the session's text");
        fs::remove_file(f.file(1)).unwrap();
        scan(&f.db, &[root], |_, _| {}).unwrap();
        assert!(find("icono").is_empty());
    }

    #[test]
    fn summary_first_real_prompt_and_tools_are_indexed() {
        let f = Fixture::new();
        let tools = line(json!({"type": "assistant", "timestamp": "2026-01-01T00:00:01Z", "message": {"content": [
            {"type": "tool_use", "name": "Edit", "input": {"file_path": "C:\\work\\deck\\src\\app.js"}}, {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}},
            {"type": "tool_use", "name": "Edit", "input": {"file_path": "C:\\work\\deck\\src\\app.js"}}]}}));
        let side = line(json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "tool_use", "name": "Task", "input": {}}]}}));
        f.write(1, &format!("{}{}{}{tools}{side}", line(json!({"type": "summary", "summary": "  Login   fix ", "leafUuid": "x"})),
            f.user("/clear", "2026-01-01T00:00:00Z"), f.user("fix the **login** in C:\\work\\deck\\src\\app.js", "2026-01-01T00:00:00Z")));
        f.sync(1);
        let row = f.row(1);
        assert_eq!((row["summary"].as_str(), row["code_title"].as_str()), (Some("Login fix"), Some("fix the login in app.js")));
        let used = all(&f.db, "SELECT tool, path FROM session_tools ORDER BY tool", []).unwrap();
        assert_eq!(used, vec![json!({"tool": "Bash", "path": ""}), json!({"tool": "Edit", "path": "C:\\work\\deck\\src\\app.js"})]);
        assert_eq!(f.session(1)["codeTitle"], "fix the login in app.js");
        f.write(1, &f.user("short", "2026-02-01T00:00:00Z"));
        f.sync(1);
        assert!(all(&f.db, "SELECT * FROM session_tools", []).unwrap().is_empty(), "a rebuilt session forgets the tools it no longer has");
        f.write(1, &f.user("short", "2026-02-01T00:00:00Z"));
        fs::remove_file(f.file(1)).unwrap();
        f.scan();
        assert!(all(&f.db, "SELECT * FROM session_tools", []).unwrap().is_empty());
    }

    #[test]
    fn version_six_index_gains_columns_and_rereads_without_losing_user_data() {
        let f = Fixture::new();
        f.write(1, &(line(json!({"type": "summary", "summary": "Kept"})) + &f.user("hello there", "2026-01-01T00:00:00Z")));
        f.sync(1);
        save_group(&f.db, &id(1), Some("Manual")).unwrap();
        f.db.execute_batch("ALTER TABLE sessions DROP COLUMN summary; ALTER TABLE sessions DROP COLUMN code_title; DROP TABLE session_tools; DROP TABLE session_vocab; PRAGMA user_version = 6").unwrap();
        let file = f.dir.0.join("nested/deck.db");
        f.db.close().unwrap();
        let db = open_index(file.to_str().unwrap()).unwrap();
        assert_eq!(all(&db, "PRAGMA user_version", []).unwrap()[0]["user_version"], 7);
        assert_eq!(all(&db, "SELECT mtime, summary, code_title FROM sessions", []).unwrap(), vec![json!({"mtime": null, "summary": null, "code_title": null})]);
        assert_eq!(all(&db, "SELECT session_id, name FROM session_group", []).unwrap(), vec![json!({"session_id": id(1), "name": "Manual"})]);
        assert_eq!(list_sessions(&db).unwrap().len(), 1, "the cached session shows while it is read again");
        scan(&db, &[f.dir.0.join("projects").to_string_lossy().into_owned()], |_, _| {}).unwrap();
        assert_eq!(all(&db, "SELECT summary, code_title FROM sessions", []).unwrap(), vec![json!({"summary": "Kept", "code_title": "hello there"})]);
        assert_eq!(all(&db, "SELECT COUNT(*) AS n FROM session_text", []).unwrap()[0]["n"], 1, "the message index is not doubled");
        assert!(all(&db, "SELECT term FROM session_vocab", []).unwrap().iter().any(|row| row["term"] == "hello"));
    }

    #[test]
    fn find_ranks_filters_and_forgives_typos() {
        let f = Fixture::new();
        let edit = |path: &str| line(json!({"type": "assistant", "timestamp": "2026-03-01T00:00:01Z", "message": {"content": [{"type": "tool_use", "name": "Edit", "input": {"file_path": path}}]}}));
        f.write(1, &(f.user("billing invoice invoice invoice", "2026-03-01T00:00:00Z") + &edit("C:\\work\\deck\\src\\billing.rs")));
        f.write(2, &f.user(&format!("{} invoice {}", "lorem ipsum dolor sit amet ".repeat(8), "consectetur adipiscing ".repeat(8)), "2026-06-01T00:00:00Z"));
        f.write(3, &f.user("gardening notes about tomatoes", "2026-04-01T00:00:00Z"));
        f.scan();
        let sessions = list_sessions(&f.db).unwrap();
        let find = |query: &str| find_text(&f.db, &sessions, query, &[]).unwrap().iter().map(|r| r["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let ranked = find_text(&f.db, &sessions, "invoice", &[]).unwrap();
        assert_eq!(ranked.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(), [json!(id(1)), json!(id(2))], "the denser message ranks first");
        assert!(ranked[0]["snippet"].as_str().unwrap().contains("invoice"));
        assert_eq!(find("tomato"), [id(3)], "a prefix finds the word");
        assert_eq!(find("invoise"), [id(1), id(2)], "a typo finds the closest words");
        assert_eq!(find("nvoic"), [id(1), id(2)], "so does the middle of a word");
        assert!(find("zzzzqq").is_empty());
        assert_eq!(find("invoice tool:edit"), [id(1)]);
        assert_eq!(find("tool:EDIT"), [id(1)]);
        assert_eq!(find("file:src/billing.rs"), [id(1)]);
        assert_eq!(find("invoice file:SRC\\BILLING"), [id(1)]);
        assert!(find("file:nothing.rs").is_empty());
        assert_eq!(find("invoice after:2026-05-01"), [id(2)]);
        assert_eq!(find("invoice before:2026-05-01"), [id(1)]);
        assert_eq!(find("after:2026-03-15 before:2026-05-01"), [id(3)], "filters alone list the chats that pass");
        assert_eq!(find("invoice folder:nowhere"), Vec::<String>::new());
        let home = Path::new(&f.cwd).file_name().unwrap().to_string_lossy().to_lowercase();
        assert_eq!(find(&format!("tomato folder:{home}")), [id(3)]);
        assert!(find("").is_empty() && find("folder:").is_empty());
        let accounts = [json!({"id": "main", "name": "Main account", "configDir": f.dir.0.to_string_lossy()}), json!({"id": "other", "name": "Other", "configDir": "X:\\nowhere"})];
        let by = |query: &str| find_text(&f.db, &sessions, query, &accounts).unwrap().len();
        assert_eq!((by("account:main"), by("account:MAIN tomato"), by("account:other"), by("account:nobody")), (3, 1, 0, 0));
    }

    #[test]
    fn joins_with_several_origins_go_to_the_latest_one() {
        let f = Fixture::new();
        f.joined();
        f.write(8, &fs::read_to_string(f.file(9)).unwrap());
        f.sync(8);
        assert!(f.index()["ambiguous"].as_array().unwrap().iter().any(|s| s["id"] == id(10)), "two origins that ended together stay for Claude");
        f.append(8, &f.user("a later turn", "2026-04-01T12:00:00Z"));
        f.sync(8);
        assert_eq!(f.session(10)["parentId"], id(8));
        assert!(!f.index()["ambiguous"].as_array().unwrap().iter().any(|s| s["id"] == id(10)));
    }
}
