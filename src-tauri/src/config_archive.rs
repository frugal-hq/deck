use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::{backup::{Backup, StepResult}, Connection, OpenFlags, MAIN_DB};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Cursor, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use crate::accounts::{array, string, Accounts};
use crate::consolidation::safe_relative;

const SETTINGS: &str = ".frugal-deck/settings.json";
const UI: &str = ".frugal-deck/ui.json";
const MCP: &str = ".frugal-deck/store/.claude.json";
const INSTALLED: &str = ".frugal-deck/store/plugins/installed_plugins.json";
const CACHE: &str = ".frugal-deck/store/plugins/cache/";
const POOL: &str = ".frugal/accounts.json";
const DB: &str = ".frugal-deck/deck.db";
const JSON_FILES: &[&str] = &[
    SETTINGS, UI, MCP, INSTALLED, POOL, ".frugal-deck/store/settings.json",
    ".frugal-deck/store/plugins/known_marketplaces.json", ".frugal-deck/mcp-backup.json",
    ".frugal/heads-up.json", ".frugal/notices.json", ".frugal/performance.json", ".frugal/plans.json",
];
const SECRET_FIELDS: &[&str] = &["headers", "env", "mcpoauth", "claudeaioauth", "oauthaccount", "userid", "machineid"];
const HOME: &str = "${USERPROFILE}";
const FORMAT: &str = "frugal-deck-config";
const VERSION: u8 = 1;
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
const MAX_JSON: u64 = 16 * 1024 * 1024;
const MAX_FILES: usize = 30_000;
const MAGIC: &[u8; 8] = b"FDKCFG\r\n";
const HEADER: usize = 41;
const ITERATIONS: u32 = 600_000;
const TAG_SIZE: usize = 16;
static CONFIG_IO: Mutex<()> = Mutex::new(());

type Files = BTreeMap<String, Vec<u8>>;
type Config = BTreeMap<String, Value>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    format: String,
    format_version: u8,
    deck_version: String,
    created: String,
    encrypted: bool,
    parts: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    id: String,
    name: String,
    kind: String,
    #[serde(skip_serializing)]
    credential: Option<String>,
    #[serde(skip_serializing)]
    requires_auth: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    servers: usize,
    plugins: usize,
    accounts: usize,
    sessions: usize,
    restored_accounts: usize,
    needs_sign_in: Vec<Account>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inspection {
    encrypted: bool,
    fingerprint: String,
    summary: Option<Summary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Imported {
    summary: Summary,
    ui: Option<Value>,
    plugins: Vec<String>,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("{e}"))?;
    Ok(bytes)
}

fn cipher(password: &str, salt: &[u8], iterations: u32) -> Aes256Gcm {
    let mut key = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut key);
    Aes256Gcm::new((&key).into())
}

// WebCrypto wire format, byte offsets: magic [0,8), version [8], PBKDF2 iteration count
// [9,13) (uint32 big endian), salt [13,29), nonce [29,41), ciphertext [41,end).
// Derive an AES-256 key with PBKDF2, SHA-256 and UTF-8 password bytes. AES-GCM takes
// the nonce as iv and bytes [0,41) as additionalData, with the 128-bit tag appended
// to the ciphertext. The authenticated plaintext is a normal ZIP.
fn encrypt(mut zip: Vec<u8>, password: &str) -> Result<Vec<u8>> {
    let salt = random::<16>()?;
    let nonce = random::<12>()?;
    let mut header = Vec::with_capacity(HEADER + zip.len() + TAG_SIZE);
    header.extend(MAGIC);
    header.push(VERSION);
    header.extend(ITERATIONS.to_be_bytes());
    header.extend(salt);
    header.extend(nonce);
    let tag = cipher(password, &salt, ITERATIONS)
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), &header, &mut zip)
        .map_err(|_| anyhow!("Could not encrypt the config."))?;
    header.extend(zip);
    header.extend(tag);
    Ok(header)
}

fn decrypt(mut data: Vec<u8>, password: &str) -> Result<Vec<u8>> {
    ensure!(data.len() > HEADER + TAG_SIZE && data[8] == VERSION, "Invalid encrypted config header.");
    let (header, body) = data.split_at_mut(HEADER);
    let (body, tag) = body.split_at_mut(body.len() - TAG_SIZE);
    let iterations = u32::from_be_bytes(header[9..13].try_into()?);
    ensure!((ITERATIONS..=2_000_000).contains(&iterations), "Invalid PBKDF2 iteration count.");
    cipher(password, &header[13..29], iterations)
        .decrypt_in_place_detached(Nonce::from_slice(&header[29..41]), header, body, Tag::from_slice(tag))
        .map_err(|_| anyhow!(crate::i18n::t("config.wrong-password", &[])))?;
    data.truncate(data.len() - TAG_SIZE);
    data.drain(..HEADER);
    Ok(data)
}

// ZIP names are canonical and Windows-safe, including when read on another platform.
fn relative(name: &str) -> bool {
    !name.is_empty() && name.len() <= 1024 && name.split('/').all(|part| {
        let stem = part.split('.').next().unwrap().trim_end().to_ascii_uppercase();
        !part.is_empty() && !part.ends_with(['.', ' '])
            && !part.chars().any(|c| c.is_control() || "\\:<>|\"?*".contains(c))
            && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            && !["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            }))
            && !part.contains('~')
    })
}

fn safe_path(home: &Path, name: &str) -> Result<PathBuf> {
    ensure!(relative(name), "Unsafe archive path: {name}");
    let path = home.join(name);
    safe_relative(home, &path).map_err(|e| anyhow!(e))?;
    Ok(path)
}

fn read_bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "Config archive size limit exceeded.");
    Ok(bytes)
}

fn read_file(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    match File::open(path) {
        Ok(file) => Ok(Some(read_bounded(file, limit).with_context(|| path.display().to_string())?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| path.display().to_string()),
    }
}

fn insert_file(files: &mut Files, total: &mut u64, name: String, bytes: Vec<u8>) -> Result<()> {
    *total += bytes.len() as u64;
    ensure!(*total <= MAX_ARCHIVE && files.len() < MAX_FILES, "Config archive size limit exceeded.");
    ensure!(files.insert(name, bytes).is_none(), "Duplicate archive entry.");
    Ok(())
}

fn zip_files(files: &Files) -> Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in files {
        writer.start_file(name, options)?;
        writer.write_all(bytes)?;
    }
    Ok(writer.finish()?.into_inner())
}

fn unzip(data: Vec<u8>) -> Result<Files> {
    ensure!(data.starts_with(b"PK\x03\x04"), "Expected a ZIP archive.");
    let mut zip = ZipArchive::new(Cursor::new(data))?;
    ensure!(zip.len() <= MAX_FILES, "Too many archive entries.");
    zip.validate_header_consistency()?;
    let mut files = Files::new();
    let mut seen = BTreeSet::new();
    let mut total = 0;
    for i in 0..zip.len() {
        let file = zip.by_index(i)?;
        let name = std::str::from_utf8(file.name_raw())?.to_owned();
        ensure!(relative(&name) && file.is_file() && !file.is_symlink(), "Unsafe archive entry: {name}");
        ensure!(seen.insert(name.to_lowercase()), "Duplicate archive entry: {name}");
        let size = file.size();
        let limit = if JSON_FILES.contains(&name.as_str()) || name == "manifest.json" { MAX_JSON } else { MAX_ENTRY };
        ensure!(size <= limit && total + size <= MAX_ARCHIVE, "Config archive size limit exceeded.");
        let bytes = read_bounded(file, size)?;
        ensure!(bytes.len() as u64 == size, "Invalid size for archive entry: {name}");
        insert_file(&mut files, &mut total, name, bytes)?;
    }
    Ok(files)
}

fn portable_path(text: &str, home: &str, importing: bool) -> Result<Option<String>> {
    let path = text.replace('\\', "/");
    if importing {
        if path == HOME { return Ok(Some(home.to_owned())); }
        if let Some(suffix) = path.strip_prefix(HOME).and_then(|path| path.strip_prefix('/')) {
            ensure!(relative(suffix), "Invalid USERPROFILE path.");
            return Ok(Some(format!("{home}/{suffix}")));
        }
    } else if let Some(prefix) = path.get(..home.len()).filter(|prefix| prefix.eq_ignore_ascii_case(home)) {
        let rest = &path[prefix.len()..];
        if rest.is_empty() { return Ok(Some(HOME.to_owned())); }
        if let Some(suffix) = rest.strip_prefix('/') {
            ensure!(relative(suffix), "Invalid USERPROFILE path.");
            return Ok(Some(format!("{HOME}/{suffix}")));
        }
    }
    Ok(None)
}

fn convert(value: &mut Value, home: &str, importing: bool, strip: bool) -> Result<()> {
    match value {
        Value::Object(fields) => {
            if strip { fields.retain(|key, _| !SECRET_FIELDS.contains(&key.to_ascii_lowercase().as_str())); }
            let mut renamed = serde_json::Map::new();
            for (key, mut item) in std::mem::take(fields) {
                let key = portable_path(&key, home, importing)?.unwrap_or(key);
                convert(&mut item, home, importing, strip)?;
                ensure!(renamed.insert(key, item).is_none(), "Duplicate config path.");
            }
            *fields = renamed;
        }
        Value::Array(items) => {
            for item in items { convert(item, home, importing, strip)?; }
        }
        Value::String(text) => {
            if let Some(path) = portable_path(text, home, importing)? { *text = path; }
        }
        _ => {}
    }
    Ok(())
}

fn convert_config(name: &str, value: &mut Value, home: &Path, importing: bool, strip: bool) -> Result<()> {
    let home = home.to_string_lossy().replace('\\', "/");
    let home = home.trim_end_matches('/');
    convert(value, home, importing, strip)?;
    if name == UI {
        // The renderer stores structured preferences as JSON strings in localStorage.
        for text in value.as_object_mut().into_iter().flat_map(|fields| fields.values_mut()) {
            let Value::String(text) = text else { continue };
            if let Ok(mut nested @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
                convert(&mut nested, home, importing, strip)?;
                *text = serde_json::to_string(&nested)?;
            }
        }
    }
    Ok(())
}

fn config_object(name: &str, bytes: &[u8]) -> Result<Value> {
    let value: Value = serde_json::from_slice(bytes).with_context(|| format!("Invalid JSON: {name}"))?;
    ensure!(value.is_object(), "Expected a JSON object: {name}");
    Ok(value)
}

fn home_relative(home: &Path, path: &str) -> Option<String> {
    match portable_path(path, home.to_string_lossy().replace('\\', "/").trim_end_matches('/'), false) {
        Ok(Some(path)) => path.strip_prefix(HOME)?.strip_prefix('/').map(str::to_owned),
        Ok(None) => {
            let path = path.replace('\\', "/");
            relative(&path).then_some(path)
        }
        Err(_) => None,
    }
}

fn account_files(home: &Path, config: &Config) -> (Vec<Account>, BTreeSet<String>) {
    let mut accounts = Vec::new();
    let mut projects = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let null = Value::Null;
    let settings = config.get(SETTINGS).unwrap_or(&null);
    let pool = config.get(POOL).unwrap_or(&null);
    let mut add = |id: &str, name: &str, kind: &str, root: Option<String>, filename: &str, requires_auth| {
        if id.is_empty() || !ids.insert(id.to_owned()) { return; }
        if kind == "claude" {
            if let Some(root) = &root { projects.insert(format!("{root}/projects/")); }
        }
        let name = settings["labels"][id].as_str().unwrap_or(name);
        accounts.push(Account {
            id: id.to_owned(), name: if name.is_empty() { id } else { name }.to_owned(), kind: kind.to_owned(),
            credential: root.map(|root| format!("{root}/{filename}")), requires_auth,
        });
    };
    add("main", "Main", "claude", Some(".claude".into()), ".credentials.json", true);
    for account in array(&settings["accounts"]) {
        let root = home_relative(home, string(&account["configDir"]))
            .filter(|root| !root.contains('/') && (root == ".claude" || root.starts_with(".claude-")));
        add(string(&account["id"]), string(&account["name"]), "claude", root, ".credentials.json", true);
    }
    let entries = &pool["accounts"];
    let entries = entries.as_array().map_or_else(|| std::slice::from_ref(entries), Vec::as_slice);
    for account in entries {
        let kind = string(&account["kind"]);
        let (field, default, filename) = match kind {
            "claude" => ("config_dir", ".claude", ".credentials.json"),
            "codex" => ("home", ".codex", "auth.json"),
            "grok" => ("home", ".grok", "auth.json"),
            "antigravity" => ("home", "", ".gemini/antigravity-cli/antigravity-oauth-token"),
            "opencode" => ("data_dir", "", "opencode/auth.json"),
            "api" => ("data_dir", "", "key"),
            "gemini" => ("home", "", ".gemini/.env"),
            _ => continue,
        };
        let path = string(&account[field]);
        let root = if path.is_empty() { relative(default).then(|| default.to_owned()) } else { home_relative(home, path) };
        let root = root.filter(|root| {
            if kind == "claude" {
                !root.contains('/') && (root == ".claude" || root.starts_with(".claude-"))
            } else {
                root.starts_with(".frugal/") || matches!((kind, root.as_str()), ("codex", ".codex") | ("grok", ".grok"))
            }
        });
        let models = array(&account["models"]);
        let free = |model: &Value| string(model).ends_with(":free") || string(model).ends_with("-free");
        let requires_auth = kind != "opencode" || if models.is_empty() { !free(&account["model"]) } else { !models.iter().all(free) };
        add(string(&account["id"]), string(&account["name"]), kind, root, filename, requires_auth);
    }
    (accounts, projects)
}

fn credentials(accounts: &[Account]) -> BTreeSet<&str> {
    accounts.iter().filter_map(|account| account.credential.as_deref()).chain([
        ".frugal-deck/store/.credentials.json", ".codex/auth.json", ".grok/auth.json", ".gemini/.env",
    ]).collect()
}

fn cache_file(name: &str) -> bool {
    let Some(name) = name.strip_prefix(CACHE) else { return false };
    name.split('/').count() >= 4 && !name.split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        matches!(part.as_str(), ".git" | ".credentials.json" | "auth.json" | "key" | ".env" | "antigravity-oauth-token")
            || [".pem", ".key", ".pfx", ".p12"].iter().any(|suffix| part.ends_with(suffix))
    })
}

fn transcript<'a>(name: &'a str, projects: &BTreeSet<String>) -> Option<&'a str> {
    projects.iter().find_map(|root| name.strip_prefix(root)).filter(|rest| rest.ends_with(".jsonl") && rest.contains('/'))
}

fn add_tree(home: &Path, root: &str, files: &mut Files, total: &mut u64, include: &impl Fn(&str) -> bool, strip: bool) -> Result<()> {
    let path = safe_path(home, root)?;
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| path.display().to_string()),
    };
    for entry in entries {
        let entry = entry?;
        let name = format!("{root}/{}", entry.file_name().to_str().context("Invalid file name.")?);
        let ty = entry.file_type()?;
        if ty.is_dir() && entry.file_name() != ".git" {
            add_tree(home, &name, files, total, include, strip)?;
        } else if ty.is_file() && include(&name) {
            let path = safe_path(home, &name)?;
            let Some(mut bytes) = read_file(&path, MAX_ENTRY.min(MAX_ARCHIVE - *total))? else { continue };
            if strip && name.to_ascii_lowercase().ends_with(".json") {
                if let Ok(mut json) = serde_json::from_slice(&bytes) {
                    convert_config(&name, &mut json, home, false, true)?;
                    bytes = serde_json::to_vec_pretty(&json)?;
                }
            }
            insert_file(files, total, name, bytes)?;
        }
    }
    Ok(())
}

fn timestamp() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?)
}

fn copy_database(from: &Connection, to: &mut Connection) -> Result<()> {
    let backup = Backup::new(from, to)?;
    for _ in 0..50 {
        if backup.step(-1)? == StepResult::Done { return Ok(()); }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("Deck's session database is busy. Try again.")
}

fn database_snapshot(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    match fs::metadata(path) {
        Ok(meta) => ensure!(meta.len() <= limit, "Deck's session database is too large."),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut snapshot = Connection::open_in_memory()?;
    copy_database(&source, &mut snapshot)?;
    let mut bytes = snapshot.serialize(MAIN_DB)?.to_vec();
    ensure!(bytes.len() as u64 <= limit, "Deck's session database is too large.");
    // SQLite's deserialize API requires rollback mode. The backup above includes
    // committed WAL pages; these header flags make that standalone copy readable.
    ensure!(bytes.len() >= 100, "Invalid Deck database.");
    bytes[18..20].fill(1);
    Ok(Some(bytes))
}

fn open_snapshot(bytes: &[u8]) -> Result<Connection> {
    ensure!(bytes.starts_with(b"SQLite format 3\0"), "Invalid Deck database.");
    let mut snapshot = Connection::open_in_memory()?;
    snapshot.pragma_update(None, "trusted_schema", false)?;
    snapshot.deserialize_read_exact(MAIN_DB, bytes, bytes.len(), false)?;
    snapshot.prepare("SELECT id, file, cwd FROM sessions LIMIT 0")?;
    let integrity: String = snapshot.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    ensure!(integrity == "ok", "Invalid Deck database.");
    Ok(snapshot)
}

fn portable_database(bytes: &[u8], home: &Path, importing: bool) -> Result<Vec<u8>> {
    let mut snapshot = open_snapshot(bytes)?;
    let home = home.to_string_lossy().replace('\\', "/");
    let transaction = snapshot.transaction()?;
    for (table, column) in [("sessions", "file"), ("sessions", "cwd"), ("group_workspace", "workspace"), ("workspace_parent", "name"), ("workspace_parent", "parent")] {
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?)", [table], |row| row.get(0),
        )?;
        if !exists { continue; }
        let mut query = transaction.prepare(&format!("SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"))?;
        let rows = query.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?;
        let mut changes = Vec::new();
        for row in rows {
            let (id, path) = row?;
            if let Some(path) = portable_path(&path, home.trim_end_matches('/'), importing)? { changes.push((id, path)); }
        }
        let mut update = transaction.prepare(&format!("UPDATE {table} SET {column} = ? WHERE rowid = ?"))?;
        for (id, path) in changes { update.execute((&path, id))?; }
    }
    transaction.commit()?;
    Ok(snapshot.serialize(MAIN_DB)?.to_vec())
}

fn export(home: &Path, deck_version: &str, offline: bool, sensitive: bool, password: &str) -> Result<Vec<u8>> {
    ensure!(!sensitive || !password.is_empty(), "{}", crate::i18n::t("config.password-required", &[]));
    let mut files = Files::new();
    let mut config = Config::new();
    let mut total = 0;
    for name in JSON_FILES {
        let Some(bytes) = read_file(&safe_path(home, name)?, MAX_JSON)? else { continue };
        let value = config_object(name, &bytes)?;
        config.insert((*name).into(), value.clone());
        let mut portable = value;
        convert_config(name, &mut portable, home, false, !sensitive)?;
        insert_file(&mut files, &mut total, (*name).into(), serde_json::to_vec_pretty(&portable)?)?;
    }
    if offline {
        add_tree(home, CACHE.trim_end_matches('/'), &mut files, &mut total, &cache_file, !sensitive)?;
    }
    if sensitive {
        let (accounts, projects) = account_files(home, &config);
        for name in credentials(&accounts) {
            if let Some(bytes) = read_file(&safe_path(home, name)?, MAX_ENTRY.min(MAX_ARCHIVE - total))? {
                insert_file(&mut files, &mut total, name.into(), bytes)?;
            }
        }
        for root in &projects {
            add_tree(home, root.trim_end_matches('/'), &mut files, &mut total, &|name| transcript(name, &projects).is_some(), false)?;
        }
        if let Some(bytes) = database_snapshot(&safe_path(home, DB)?, MAX_ENTRY.min(MAX_ARCHIVE - total))? {
            let bytes = portable_database(&bytes, home, false)?;
            insert_file(&mut files, &mut total, DB.into(), bytes)?;
        }
    }
    let manifest = Manifest {
        format: FORMAT.into(), format_version: VERSION, deck_version: deck_version.into(),
        created: crate::elevated::iso(timestamp()?), encrypted: sensitive, parts: files.keys().cloned().collect(),
    };
    insert_file(&mut files, &mut total, "manifest.json".into(), serde_json::to_vec_pretty(&manifest)?)?;
    let zip = zip_files(&files)?;
    ensure!(zip.len() as u64 <= MAX_ARCHIVE, "Config archive size limit exceeded.");
    if sensitive { encrypt(zip, password) } else { Ok(zip) }
}

fn archive_summary(home: &Path, files: &Files, config: &Config, accounts: Vec<Account>, projects: &BTreeSet<String>) -> Summary {
    let mut servers = BTreeSet::new();
    if let Some(mcp) = config.get(MCP) {
        for source in std::iter::once(mcp).chain(mcp["projects"].as_object().into_iter().flat_map(|p| p.values())) {
            servers.extend(source["mcpServers"].as_object().into_iter().flat_map(|m| m.keys().map(|key| key.to_lowercase())));
        }
    }
    let plugins = config.get(INSTALLED).and_then(|v| v["plugins"].as_object()).map_or(0, |p| p.len());
    let sessions = files.keys().filter(|name| transcript(name, projects).is_some_and(|rest| rest.split('/').count() == 2)).count();
    let account_count = accounts.len();
    let mut restored_accounts = 0;
    let needs_sign_in = accounts.into_iter().filter(|account| {
        if !account.requires_auth { return false; }
        let Some(name) = &account.credential else { return true };
        let signed_in = |bytes: &[u8]| {
            if account.kind == "claude" {
                serde_json::from_slice::<Value>(bytes).is_ok_and(|value| value["claudeAiOauth"].is_object())
            } else if name.ends_with(".json") {
                serde_json::from_slice::<Value>(bytes).is_ok_and(|value| value.as_object().is_some_and(|map| !map.is_empty()))
            } else { bytes.iter().any(|byte| !byte.is_ascii_whitespace()) }
        };
        if let Some(bytes) = files.get(name) {
            let restored = signed_in(bytes);
            restored_accounts += usize::from(restored);
            return !restored;
        }
        !safe_path(home, name).ok().and_then(|path| read_file(&path, MAX_JSON).ok().flatten()).is_some_and(|bytes| signed_in(&bytes))
    }).collect::<Vec<_>>();
    Summary { servers: servers.len(), plugins, accounts: account_count, sessions, restored_accounts, needs_sign_in }
}

fn validate(home: &Path, data: Vec<u8>, encrypted: bool) -> Result<(Files, Config, Summary)> {
    let mut files = unzip(data)?;
    let manifest: Manifest = serde_json::from_slice(&files.remove("manifest.json").context("Missing config manifest.")?)?;
    ensure!(manifest.format == FORMAT && manifest.format_version == VERSION && manifest.encrypted == encrypted,
        "Unsupported config manifest.");
    let expected: BTreeSet<_> = manifest.parts.iter().map(String::as_str).collect();
    ensure!(expected.len() == manifest.parts.len() && expected.into_iter().eq(files.keys().map(String::as_str)),
        "Config manifest does not match the archive.");

    let mut config = Config::new();
    for (name, bytes) in &mut files {
        if JSON_FILES.contains(&name.as_str()) {
            let mut value = config_object(name, bytes)?;
            convert_config(name, &mut value, home, true, !encrypted)?;
            *bytes = serde_json::to_vec_pretty(&value)?;
            config.insert(name.clone(), value);
        }
    }
    let (accounts, projects) = account_files(home, &config);
    let secrets = credentials(&accounts);
    for name in files.keys() {
        ensure!(config.contains_key(name) || cache_file(name) || (encrypted
            && (name == DB || secrets.contains(name.as_str()) || transcript(name, &projects).is_some())), "Unexpected archive entry: {name}");
        safe_path(home, name)?;
    }
    drop(secrets);
    if let Some(db) = files.get_mut(DB) { *db = portable_database(db, home, true)?; }
    let summary = archive_summary(home, &files, &config, accounts, &projects);
    Ok((files, config, summary))
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("Missing output folder.")?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".frugal-config-{:032x}.tmp", u128::from_be_bytes(random()?)));
    let mut file = File::options().write(true).create_new(true).open(&temporary)?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() { let _ = fs::remove_file(&temporary); }
    result.with_context(|| path.display().to_string())
}

fn apply(home: &Path, files: &Files, reinstall: &[String]) -> Result<()> {
    let mut previous = Files::new();
    let mut total = 0;
    let mut targets = files.keys().map(String::as_str).collect::<BTreeSet<_>>();
    if !reinstall.is_empty() {
        targets.extend([INSTALLED, ".frugal-deck/store/settings.json", ".frugal-deck/store/plugins/known_marketplaces.json"]);
    }
    for name in targets {
        let path = safe_path(home, name)?;
        let limit = MAX_ENTRY.min(MAX_ARCHIVE - total);
        let current = if name == DB { database_snapshot(&path, limit)? } else { read_file(&path, limit)? };
        if let Some(bytes) = current { insert_file(&mut previous, &mut total, name.into(), bytes)?; }
    }
    if !reinstall.is_empty() {
        for root in [CACHE.trim_end_matches('/'), ".frugal-deck/store/plugins/marketplaces"] {
            add_tree(home, root, &mut previous, &mut total,
                &|name| !files.contains_key(name) && reinstall.iter().filter_map(|id| id.rsplit_once('@')).any(|(plugin, market)|
                    name.starts_with(&format!("{CACHE}{market}/{plugin}/")) || name.starts_with(&format!(".frugal-deck/store/plugins/marketplaces/{market}/"))
                ), false)?;
        }
    }
    if !previous.is_empty() {
        let time = timestamp()?;
        let backup = safe_path(home, &format!(".frugal-deck/backups/config-{time}-{:016x}.zip", u64::from_be_bytes(random()?)))?;
        atomic_write(&backup, &zip_files(&previous)?)?;
    }

    let mut written = Vec::new();
    let result = (|| -> Result<()> {
        for (name, data) in files.iter().filter(|(name, _)| name.as_str() != DB) {
            atomic_write(&safe_path(home, name)?, data)?;
            written.push(name);
        }
        if let Some(data) = files.get(DB) {
            let snapshot = open_snapshot(data)?;
            let path = safe_path(home, DB)?;
            if previous.contains_key(DB) {
                copy_database(&snapshot, &mut Connection::open(path)?)?;
            } else {
                atomic_write(&path, data)?;
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut failures = Vec::new();
        for name in written.into_iter().rev() {
            let restored = safe_path(home, name).and_then(|path| match previous.get(name) {
                Some(bytes) => atomic_write(&path, bytes),
                None => Ok(fs::remove_file(path)?),
            });
            if let Err(error) = restored { failures.push(format!("{error:#}")); }
        }
        if !failures.is_empty() { bail!("{error:#}\nRollback failed: {}", failures.join("\n")); }
        return Err(error);
    }
    Ok(())
}

fn read_archive(path: &Path) -> Result<Vec<u8>> {
    read_file(path, MAX_ARCHIVE + HEADER as u64 + TAG_SIZE as u64)?.context("Config archive was not found.")
}

fn open_archive(home: &Path, data: Vec<u8>, password: Option<&str>) -> Result<(Files, Config, Summary)> {
    let encrypted = data.starts_with(MAGIC);
    let data = if encrypted {
        decrypt(data, password.filter(|password| !password.is_empty()).context("Password required.")?)?
    } else { data };
    validate(home, data, encrypted).with_context(|| crate::i18n::t("config.invalid", &[]))
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> std::result::Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || work().map_err(|e| format!("{e:#}")))
        .await.map_err(|e| e.to_string())?
}

fn home(app: &AppHandle) -> PathBuf { app.state::<Mutex<Accounts>>().lock().unwrap().home.clone() }

#[tauri::command]
pub async fn config_pick(app: AppHandle, window: tauri::WebviewWindow, save: bool, encrypted: bool) -> std::result::Result<Option<PathBuf>, String> {
    blocking(move || {
        let picker = app.dialog().file().set_parent(&window).add_filter("ZIP", &["zip"]);
        let path = if save {
            picker.set_file_name(if encrypted { "frugal-deck-config-encrypted.zip" } else { "frugal-deck-config.zip" }).blocking_save_file()
        } else { picker.blocking_pick_file() };
        path.map(|path| path.into_path().map_err(Into::into)).transpose()
    }).await
}

#[tauri::command]
pub async fn config_export(app: AppHandle, path: PathBuf, offline: bool, sensitive: bool, password: String) -> std::result::Result<(), String> {
    blocking(move || {
        let _guard = CONFIG_IO.lock().unwrap();
        let data = export(&home(&app), &app.package_info().version.to_string(), offline, sensitive, &password)?;
        atomic_write(&path, &data)
    }).await
}

#[tauri::command]
pub async fn config_inspect(app: AppHandle, path: PathBuf, password: Option<String>) -> std::result::Result<Inspection, String> {
    blocking(move || {
        let data = read_archive(&path)?;
        let fingerprint = format!("{:x}", Sha256::digest(&data));
        let encrypted = data.starts_with(MAGIC);
        let summary = if encrypted && password.is_none() { None }
            else { Some(open_archive(&home(&app), data, password.as_deref())?.2) };
        Ok(Inspection { encrypted, fingerprint, summary })
    }).await
}

#[tauri::command]
pub async fn config_import(app: AppHandle, path: PathBuf, password: Option<String>, fingerprint: String) -> std::result::Result<Imported, String> {
    blocking(move || {
        let _guard = CONFIG_IO.lock().unwrap();
        ensure!(app.state::<crate::chat::Chats>().open_accounts().is_empty(), "{}", crate::i18n::t("config.import.closed-chats", &[]));
        let data = read_archive(&path)?;
        ensure!(format!("{:x}", Sha256::digest(&data)) == fingerprint, "{}", crate::i18n::t("config.changed", &[]));
        let state = app.state::<Mutex<Accounts>>();
        let accounts = state.lock().unwrap();
        let (files, mut config, summary) = open_archive(&accounts.home, data, password.as_deref())?;
        let plugins = config.get(INSTALLED).and_then(|value| value["plugins"].as_object()).into_iter().flatten()
            .filter(|(id, installs)| crate::plugins::valid_id(id) && array(installs).iter().any(|entry| {
                let folder = string(&entry["installPath"]);
                home_relative(&accounts.home, folder).is_none_or(|path| !path.starts_with(CACHE)
                    || !files.keys().any(|name| name.starts_with(&format!("{path}/"))))
            }))
            .map(|(id, _)| id.clone()).collect::<Vec<_>>();
        apply(&accounts.home, &files, &plugins)?;
        drop(accounts);
        crate::index::start(app);
        Ok(Imported { summary, ui: config.remove(UI), plugins })
    }).await
}

#[tauri::command]
pub async fn config_reinstall(app: AppHandle, names: Vec<String>) -> std::result::Result<Vec<String>, String> {
    crate::plugins::refresh_plugins(app, names, true).await
}

#[tauri::command]
pub fn config_reveal(app: AppHandle, path: PathBuf) -> std::result::Result<(), String> {
    app.opener().reveal_item_in_dir(path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TempHome(PathBuf);

    impl TempHome {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("frugal-config-test-{:032x}", u128::from_be_bytes(random().unwrap())));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
            atomic_write(&self.0.join(name), bytes.as_ref()).unwrap();
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn plain_export_strips_secrets_and_only_includes_requested_files() {
        let source = TempHome::new();
        let target = TempHome::new();
        source.write(MCP, json!({
            "mcpServers": {"example": {"url": "https://example.test", "headers": {"Authorization": "secret"}, "env": {"A": "secret"}}},
            "projects": {"test": {"mcpServers": {"local": {"env": {"A": "secret"}}}}},
            "mcpOAuth": "secret", "claudeAiOauth": "secret", "oauthAccount": "secret", "userID": "secret", "machineID": "secret"
        }).to_string());
        for name in [".claude/.credentials.json", ".frugal-deck/store/.credentials.json", ".codex/auth.json", ".grok/auth.json", ".gemini/.env"] {
            source.write(name, "secret");
        }
        let cached = format!("{CACHE}market/tool/1.0/plugin.json");
        source.write(&cached, r#"{"headers":{"Authorization":"secret"},"name":"tool"}"#);
        source.write(&format!("{CACHE}market/tool/1.0/key"), "secret");
        let bytes = export(&source.0, "1.2.3", false, false, "").unwrap();
        let manifest = unzip(bytes.clone()).unwrap().remove("manifest.json").unwrap();
        let manifest: Manifest = serde_json::from_slice(&manifest).unwrap();
        assert_eq!(manifest.format_version, 1);
        assert_eq!(manifest.deck_version, "1.2.3");
        assert!(!manifest.encrypted);
        let (files, _, summary) = open_archive(&target.0, bytes, None).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), vec![MCP]);
        assert!(!String::from_utf8_lossy(&files[MCP]).contains("secret"));
        assert_eq!(summary.servers, 2);
        let offline = unzip(export(&source.0, "1.2.3", true, false, "").unwrap()).unwrap();
        assert!(offline.contains_key(&cached));
        assert!(offline.values().all(|bytes| !String::from_utf8_lossy(bytes).contains("secret")));
    }

    #[test]
    fn sensitive_export_requires_password() {
        let home = TempHome::new();
        assert_eq!(export(&home.0, "1.2.3", false, true, "").unwrap_err().to_string(),
            crate::i18n::t("config.password-required", &[]));
    }

    #[test]
    fn encrypted_round_trip_and_wrong_password() {
        let source = TempHome::new();
        let target = TempHome::new();
        let credential = ".claude/.credentials.json";
        let session = ".claude/projects/demo/thread.jsonl";
        source.write(credential, r#"{"claudeAiOauth":{"accessToken":"test token"}}"#);
        source.write(".codex/auth.json", "{}");
        source.write(session, "{}\n");
        source.write(POOL, json!({"accounts":[{"id":"api","kind":"api","data_dir":source.0.join(".frugal/api-api")}]}).to_string());
        source.write(".frugal/api-api/key", "test key");
        fs::create_dir_all(source.0.join(".frugal-deck")).unwrap();
        let db = Connection::open(source.0.join(DB)).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sessions(id TEXT, file TEXT, cwd TEXT); INSERT INTO sessions VALUES ('a', 'b', 'c')").unwrap();
        let data = export(&source.0, "1.2.3", false, true, "passphrase").unwrap();
        assert!(data.starts_with(MAGIC));
        assert!(!data.windows(10).any(|bytes| bytes == b"test token"));
        let error = open_archive(&target.0, data.clone(), Some("different")).err().unwrap();
        assert_eq!(error.to_string(), crate::i18n::t("config.wrong-password", &[]));
        let (files, _, summary) = open_archive(&target.0, data, Some("passphrase")).unwrap();
        assert_eq!(summary.sessions, 1);
        assert_eq!(summary.restored_accounts, 2);
        assert!(summary.needs_sign_in.is_empty());
        apply(&target.0, &files, &[]).unwrap();
        assert_eq!(fs::read(target.0.join(credential)).unwrap(), files[credential]);
        assert_eq!(fs::read(target.0.join(session)).unwrap(), files[session]);
        assert_eq!(fs::read(target.0.join(".frugal/api-api/key")).unwrap(), b"test key");
        let restored = Connection::open(target.0.join(DB)).unwrap();
        assert_eq!(restored.query_row("SELECT id FROM sessions", [], |r| r.get::<_, String>(0)).unwrap(), "a");
    }

    #[test]
    fn portable_paths_resolve_against_the_importing_home() {
        let source = TempHome::new();
        let target = TempHome::new();
        source.write(SETTINGS, json!({"accounts":[{"configDir":source.0.join(".claude-work")}]}).to_string());
        source.write(MCP, json!({"projects":{source.0.join("work").to_string_lossy():{"mcpServers":{}}}}).to_string());
        let data = export(&source.0, "1.2.3", false, false, "").unwrap();
        let files = unzip(data.clone()).unwrap();
        assert_eq!(config_object(SETTINGS, &files[SETTINGS]).unwrap()["accounts"][0]["configDir"], format!("{HOME}/.claude-work"));
        let (_, cfg, _) = open_archive(&target.0, data, None).unwrap();
        let target = target.0.to_string_lossy().replace('\\', "/");
        assert_eq!(cfg[SETTINGS]["accounts"][0]["configDir"], format!("{target}/.claude-work"));
        assert!(cfg[MCP]["projects"].get(format!("{target}/work")).is_some());
    }

    #[test]
    fn import_rejects_unsafe_and_foreign_entries() {
        let home = TempHome::new();
        for name in ["../outside.json", "C:/outside.json", "/outside.json", ".frugal-deck/../settings.json", ".frugal-deck/settings.json:stream", ".frugal-deck/CON.txt"] {
            let zip = zip_files(&Files::from([(name.into(), b"{}".to_vec())])).unwrap();
            assert!(unzip(zip).is_err(), "{name}");
        }
        let zip = zip_files(&Files::from([("unrelated.json".into(), b"{}".to_vec())])).unwrap();
        assert!(open_archive(&home.0, zip, None).is_err());
    }

    #[test]
    fn import_backs_up_every_overwritten_file() {
        let home = TempHome::new();
        let before = Files::from([(SETTINGS.into(), b"{\"old\":true}".to_vec()), (UI.into(), b"{\"old\":\"yes\"}".to_vec())]);
        for (name, bytes) in &before { home.write(name, bytes); }
        let files = Files::from([(SETTINGS.into(), b"{}".to_vec()), (UI.into(), b"{}".to_vec())]);
        apply(&home.0, &files, &[]).unwrap();
        let backup = fs::read_dir(home.0.join(".frugal-deck/backups")).unwrap().next().unwrap().unwrap();
        assert_eq!(unzip(fs::read(backup.path()).unwrap()).unwrap(), before);
        for (name, bytes) in files { assert_eq!(fs::read(home.0.join(name)).unwrap(), bytes); }
    }

    #[test]
    fn webcrypto_header_and_tag() {
        // Produced with WebCrypto using the documented slices and UTF-8 password.
        let fixture = vec![
            70, 68, 75, 67, 70, 71, 13, 10, 1, 0, 9, 39, 192, 13, 14, 15, 16, 17, 18, 19,
            20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40,
            242, 136, 6, 53, 40, 67, 64, 187, 152, 244, 144, 171, 176, 115, 212, 177, 171, 107,
            240, 30, 196, 23, 160, 236, 201,
        ];
        assert_eq!(decrypt(fixture, "webcrypto test").unwrap(), b"ZIP bytes");
    }
}
