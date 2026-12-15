#![allow(dead_code)] // Status-line callers arrive in a later phase-4 slice.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use crate::index::{trim, truthy};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAIN: &str = "main";
const FRESH_MS: f64 = 5.0 * 60.0 * 1000.0;
const KEEP_DAYS: i64 = 3650;

fn now() -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0 }

pub(crate) fn read_strict(file: &Path, fallback: Value) -> Result<Value> {
    match fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(fallback),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn read_json(file: &Path, fallback: Value) -> Value { read_strict(file, fallback.clone()).unwrap_or(fallback) }

pub(crate) fn write_json(file: &Path, data: &Value) -> Result<()> {
    fs::create_dir_all(file.parent().ok_or_else(|| crate::i18n::t("error.no-parent-folder", &[]))?)?;
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(".tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(data)?)?;
    fs::rename(temporary, file)?;
    Ok(())
}

pub(crate) fn object(value: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !value.is_object() { *value = json!({}); }
    value.as_object_mut().unwrap()
}

pub(crate) fn array(value: &Value) -> &[Value] { value.as_array().map_or(&[], Vec::as_slice) }
pub(crate) fn string(value: &Value) -> &str { value.as_str().unwrap_or("") }
fn coalesce(value: &Value, fallback: Value) -> Value { if value.is_null() { fallback } else { value.clone() } }

fn resolve(path: &Path) -> Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        match part {
            Component::CurDir => {},
            Component::ParentDir => { resolved.pop(); },
            _ => resolved.push(part.as_os_str()),
        }
    }
    Ok(resolved)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().enumerate().all(|(i, c)| c.is_ascii_lowercase() || c.is_ascii_digit() || (i > 0 && c == b'-'))
}

// Home and Codex home are explicit so none of the core or tests consult the real user's files.
pub struct Accounts {
    pub home: PathBuf,
    codex_home: PathBuf,
    emails: HashMap<String, Value>,
}

impl Accounts {
    pub fn new(home: PathBuf, codex_home: PathBuf) -> Self { Self { home, codex_home, emails: HashMap::new() } }
    fn deck_dir(&self) -> PathBuf { self.home.join(".frugal-deck") }
    fn settings_file(&self) -> PathBuf { self.deck_dir().join("settings.json") }
    pub(crate) fn store_dir(&self) -> PathBuf { self.deck_dir().join("store") }
    pub(crate) fn chat_frugal_dir(&self, account: &Value) -> Option<PathBuf> {
        frugal_dir(&self.store_dir()).or_else(|| frugal_dir(Path::new(string(&account["configDir"]))))
    }
    fn frugal_file(&self) -> PathBuf { self.home.join(".frugal/accounts.json") }
    pub(crate) fn load(&self) -> Value { read_json(&self.settings_file(), json!({})) }
    pub(crate) fn save(&self, settings: &Value) -> Result<()> { write_json(&self.settings_file(), settings) }

    fn frugal_ids(&self) -> Vec<String> { self.frugal_accounts().iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect() }

    fn frugal_accounts(&self) -> Vec<Value> {
        let data = read_json(&self.frugal_file(), json!({}));
        let entries = &data["accounts"];
        let list = if entries.is_null() { vec![] } else if entries.is_array() { array(entries).to_vec() } else { vec![entries.clone()] };
        list.into_iter().filter(|v| v.is_object() || v.is_array()).collect()
    }

    fn is_account_dir(&self, dir: &Value) -> bool {
        let Some(dir) = dir.as_str().and_then(|s| resolve(Path::new(s)).ok()) else { return false; };
        dir.parent().is_some_and(|p| p.to_string_lossy().to_lowercase() == self.home.to_string_lossy().to_lowercase()) &&
            dir.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(".claude-")).is_some_and(|n|
                !n.is_empty() && n.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-')))
    }

    fn main_account(&self) -> Value { json!({"id": MAIN, "name": "Main", "configDir": self.home.join(".claude")}) }

    pub fn claude_accounts(&self) -> Vec<Value> {
        let mut found = vec![self.main_account()];
        let mut add = |id: &Value, name: &Value, dir: &Value| {
            let Some(id) = id.as_str().filter(|id| valid_id(id)) else { return; };
            if !self.is_account_dir(dir) { return; }
            let dir = resolve(Path::new(string(dir))).unwrap();
            if found.iter().any(|a| a["id"] == id || string(&a["configDir"]).to_lowercase() == dir.to_string_lossy().to_lowercase()) { return; }
            found.push(json!({"id": id, "name": if truthy(name) { name.clone() } else { json!(id) }, "configDir": dir}));
        };
        for a in array(&self.load()["accounts"]) { add(&a["id"], &a["name"], &a["configDir"]); }
        for a in self.frugal_accounts() {
            if a["kind"] == "claude" && a["enabled"] != false { add(&a["id"], &a["id"], &a["config_dir"]); }
        }
        found
    }

    pub fn primary(&self) -> Value {
        let list = self.claude_accounts();
        list.iter().find(|a| a["id"] == self.load()["primary"]).unwrap_or(&list[0]).clone()
    }
    pub fn set_primary(&self, id: &str) -> Result<()> { let mut s = self.load(); object(&mut s).insert("primary".into(), json!(id)); self.save(&s) }
    pub fn roles(&self) -> bool { self.load()["roles"] != false }
    pub fn set_roles(&self, on: bool) -> Result<()> { let mut s = self.load(); object(&mut s).insert("roles".into(), json!(on)); self.save(&s) }
    pub fn mouse(&self) -> bool { self.load()["mouse"] != false }
    pub fn set_mouse(&self, on: bool) -> Result<()> { let mut s = self.load(); object(&mut s).insert("mouse".into(), json!(on)); self.save(&s) }
    pub fn keep_transcripts(&self) -> bool { self.load()["keepTranscripts"] == true }
    pub fn set_keep_transcripts(&self, on: bool) -> Result<()> {
        let mut s = self.load();
        object(&mut s).insert("keepTranscripts".into(), json!(on));
        self.save(&s)?;
        self.apply_keep_transcripts()
    }
    // Claude Code deletes transcripts idle cleanupPeriodDays (30 by default) whenever it starts, in or out of the Deck,
    // so the value goes in each account's own settings. Off removes only the Deck's value; one bad file does not stop the rest.
    pub fn apply_keep_transcripts(&self) -> Result<()> {
        // Startup path: folds each side account's transcripts into the main account's, then links the folders.
        let main = self.home.join(".claude");
        for a in self.claude_accounts().iter().filter(|a| a["id"] != MAIN) {
            let dir = Path::new(string(&a["configDir"]));
            if let Err(error) = unify_account_dirs(dir, &main) { crate::debug_log!("accounts", "Failed to unify {}: {error}", dir.display()); }
        }
        let on = self.keep_transcripts();
        let mut failed = None;
        for a in self.claude_accounts() {
            let file = Path::new(string(&a["configDir"])).join("settings.json");
            let applied = read_strict(&file, json!({})).and_then(|mut config| {
                let days = config["cleanupPeriodDays"].as_i64();
                if on && days.is_none_or(|d| d < KEEP_DAYS) { object(&mut config).insert("cleanupPeriodDays".into(), json!(KEEP_DAYS)); }
                else if !on && days == Some(KEEP_DAYS) { object(&mut config).remove("cleanupPeriodDays"); }
                else { return Ok(()); }
                write_json(&file, &config)
            });
            if let Err(e) = applied { failed.get_or_insert(format!("{}: {e}", file.display())); }
        }
        failed.map_or(Ok(()), |e| Err(e.into()))
    }

    fn mcp_key(scope: &Value) -> Result<String> {
        for kind in ["workspace", "group"] {
            if truthy(&scope[kind]) { return Ok(format!("{kind}:{}", scope[kind].as_str().ok_or_else(|| crate::i18n::t("error.invalid-scope", &[]))?.to_lowercase())); }
        }
        let resolved = resolve(Path::new(scope["folder"].as_str().ok_or_else(|| crate::i18n::t("error.invalid-folder", &[]))?))?.to_string_lossy().into_owned();
        Ok(if cfg!(windows) { resolved.to_lowercase() } else { resolved })
    }
    // mcpOff and mcpOn: the servers, from any account or the Deck's own (mcpServers), turned off or on in a scope against mcpGlobal.
    fn scope_list(&self, field: &str, scope: &Value) -> Result<Value> {
        let s = self.load();
        Ok(coalesce(&s[field][Self::mcp_key(scope)?], json!([])))
    }
    fn set_scope_list(&self, field: &str, scope: &Value, names: &Value) -> Result<()> {
        let mut s = self.load();
        let key = Self::mcp_key(scope)?;
        let map = object(object(&mut s).entry(field).or_insert_with(|| json!({})));
        if array(names).is_empty() { map.remove(&key); } else { map.insert(key, names.clone()); }
        self.save(&s)
    }
    pub fn mcp_off(&self, scope: &Value) -> Result<Value> { self.scope_list("mcpOff", scope) }
    pub fn set_mcp_off(&self, scope: &Value, names: &Value) -> Result<()> { self.set_scope_list("mcpOff", scope, names) }
    pub fn mcp_on(&self, scope: &Value) -> Result<Value> { self.scope_list("mcpOn", scope) }
    pub fn set_mcp_on(&self, scope: &Value, names: &Value) -> Result<()> { self.set_scope_list("mcpOn", scope, names) }
    fn store_mcp_file(&self) -> PathBuf { self.store_dir().join(".claude.json") }
    fn store_mcp_config(&self) -> Result<Value> {
        let config = read_strict(&self.store_mcp_file(), json!({}))?;
        if !config.is_object() || config.get("mcpServers").is_some_and(|servers| !servers.is_object()) {
            return Err(crate::i18n::t("error.invalid-deck-store-mcp-config", &[]).into());
        }
        Ok(config)
    }
    pub(crate) fn read_deck_servers(&self) -> Result<Value> {
        Ok(coalesce(&self.store_mcp_config()?["mcpServers"], json!({})))
    }
    pub fn deck_servers(&self) -> Value { self.read_deck_servers().unwrap_or_else(|_| json!({})) }
    pub(crate) fn migrate_deck_servers(&self) -> Result<()> {
        let mut settings = read_strict(&self.settings_file(), json!({}))?;
        let Some(old) = settings.get("mcpServers") else { return Ok(()); };
        let old = old.as_object().ok_or_else(|| crate::i18n::t("error.invalid-deck-mcp-config", &[]))?;
        let mut config = self.store_mcp_config()?;
        let servers = object(config.as_object_mut().unwrap().entry("mcpServers").or_insert_with(|| json!({})));
        for (name, server) in old { servers.entry(name.clone()).or_insert_with(|| server.clone()); }
        write_json(&self.store_mcp_file(), &config)?;
        object(&mut settings).remove("mcpServers");
        self.save(&settings)
    }
    pub fn add_deck_server(&self, name: &str, config: Value) -> Result<()> {
        let mut s = self.store_mcp_config()?;
        object(object(&mut s).entry("mcpServers").or_insert_with(|| json!({}))).insert(name.to_owned(), config);
        write_json(&self.store_mcp_file(), &s)
    }
    pub fn remove_deck_server(&self, name: &str) -> Result<()> {
        let mut s = self.store_mcp_config()?;
        if s.get_mut("mcpServers").and_then(Value::as_object_mut).and_then(|servers| servers.remove(name)).is_some() {
            write_json(&self.store_mcp_file(), &s)?;
        }
        Ok(())
    }
    // main.js:317-321: the names listed for the folder, the chat's group, or any workspace it sits in, once each.
    fn chat_scope_names(&self, field: &str, folder: &Path, topic: Option<&str>, workspaces: &[String]) -> Result<Vec<Value>> {
        let mut scopes = vec![json!({"folder": folder})];
        scopes.extend(topic.map(|topic| json!({"group": topic})));
        scopes.extend(workspaces.iter().map(|workspace| json!({"workspace": workspace})));
        let mut names: Vec<Value> = Vec::new();
        for scope in &scopes {
            for name in array(&self.scope_list(field, scope)?) { if !names.contains(name) { names.push(name.clone()); } }
        }
        Ok(names)
    }
    // A chat's servers: the global list plus its folder, group and workspaces' on-lists, less their off-lists; every other server is off.
    // Returns allowedMcpServers, deniedMcpServers, the --mcp-config for Deck servers, and delegate-only names.
    // A server turned off for the chat's account or marked delegate-only stays off whatever its scopes say.
    pub fn chat_mcp(&self, account_id: &str, folder: &Path, topic: Option<&str>, workspaces: &[String], auto: (&[String], &[String])) -> Result<(Vec<Value>, Vec<Value>, Option<Value>, Vec<Value>)> {
        let s = self.load();
        let mut off = self.chat_scope_names("mcpOff", folder, topic, workspaces)?;
        let mut delegate_only: Vec<Value> = array(&s["mcpDelegateOnly"]).iter().filter(|name| !is_frugal(string(name))).cloned().collect();
        for name in auto.1.iter().filter(|name| !is_frugal(name) && array(&s["mcpAuto"]).contains(&json!(name))) {
            if !delegate_only.contains(&json!(name)) { delegate_only.push(json!(name)); }
        }
        let mut on = array(&s["mcpGlobal"]).to_vec();
        for name in self.chat_scope_names("mcpOn", folder, topic, workspaces)? { if !on.contains(&name) { on.push(name); } }
        for name in auto.0.iter().filter(|name| !is_frugal(name) && array(&s["mcpAuto"]).contains(&json!(name))) {
            off.retain(|known| known != name.as_str());
            if !on.contains(&json!(name)) { on.push(json!(name)); }
        }
        on.retain(|name| !off.contains(name) && !delegate_only.contains(name));
        // Frugal's own servers are always on: the Deck relies on them to delegate.
        for name in s["mcpTargets"].as_object().into_iter().flat_map(|map| map.keys()).filter(|name| is_frugal(name)) {
            if !on.contains(&json!(name)) { on.push(json!(name)); }
        }
        let blocked: Vec<Value> = on.iter().filter(|name| array(&s["mcpAccountsOff"][string(name)]).contains(&json!(account_id))).cloned().collect();
        on.retain(|name| !blocked.contains(name) || is_frugal(string(name)));
        let store = self.deck_servers();
        let own = self.claude_accounts().into_iter().find(|a| a["id"] == account_id)
            .map_or(Value::Null, |account| read_json(&self.claude_json(&account), json!({})));
        let mut deck: serde_json::Map<String, Value> = on.iter().filter_map(|name| {
            let name = name.as_str()?;
            if is_frugal(name) || own["mcpServers"].get(name).is_some()
                || own["projects"].as_object().is_some_and(|projects| projects.values().any(|project| project["mcpServers"].get(name).is_some())) {
                return None;
            }
            Some((name.to_owned(), store.get(name)?.clone()))
        }).collect();
        // A claude.ai connector moved to the Deck stays off while its Deck copy loads, so a chat never has both. Only its name is denied: its URL is the copy's.
        let urls: Vec<_> = deck.values().filter_map(|config| config.get("url")).collect();
        let moved: Vec<Value> = s["mcpTargets"].as_object().into_iter().flatten()
            .filter(|(name, entries)| name.starts_with("claude.ai ") && array(entries).iter().any(|entry| urls.contains(&&entry["serverUrl"])))
            .map(|(name, _)| json!(name)).collect();
        on.retain(|name| !moved.contains(name));
        deck.retain(|name, _| !moved.contains(&json!(name)));
        let off: Vec<Value> = off.into_iter().chain(blocked).chain(delegate_only.iter().cloned()).filter(|name| !is_frugal(string(name))).collect();
        let mut allowed = Vec::new();
        for name in &on { for entry in mcp_entries(&s, name, deck.get(string(name))) { if !allowed.contains(&entry) { allowed.push(entry); } } }
        let mut denied = Vec::new();
        for name in &off {
            for entry in std::iter::once(json!({"serverName": name})).chain(mcp_entries(&s, name, store.get(string(name)))) { if !denied.contains(&entry) { denied.push(entry); } }
        }
        for name in moved { let entry = json!({"serverName": name}); if !denied.contains(&entry) { denied.push(entry); } }
        // The allowlist matches by URL or command, so a server sharing one with an allowed server would load too; every other known server is denied by name.
        let known = s["mcpTargets"].as_object().into_iter().flat_map(|map| map.keys()).chain(store.as_object().into_iter().flat_map(|map| map.keys()));
        for name in known.filter(|name| !is_frugal(name) && !on.contains(&json!(name))) {
            let entry = json!({"serverName": name});
            if !denied.contains(&entry) { denied.push(entry); }
        }
        Ok((allowed, denied, (!deck.is_empty()).then(|| json!({"mcpServers": deck})), delegate_only))
    }
    // mcpAccountsOff: account ids whose chats never load a server; frugal's no_delegate_mcp and mcp_kinds: delegate access; mcpDelegateOnly: servers only delegates load.
    pub fn mcp_access(&self) -> (Value, Value, Value, Value, Value) {
        let data = read_json(&self.frugal_file(), json!({}));
        let s = self.load();
        (coalesce(&s["mcpAccountsOff"], json!({})), coalesce(&data["no_delegate_mcp"], json!([])), coalesce(&data["mcp_kinds"], json!({})), coalesce(&s["mcpDelegateOnly"], json!([])), coalesce(&s["mcpAuto"], json!([])))
    }
    // changes: { name: { accountsOff: [ids], delegates?: bool, kinds?: [kinds], delegateOnly?: bool, auto?: bool } }; omitted fields stay as they were.
    pub fn set_mcp_access(&self, changes: &serde_json::Map<String, Value>) -> Result<()> {
        let mut s = self.load();
        let off = object(object(&mut s).entry("mcpAccountsOff").or_insert_with(|| json!({})));
        for (name, change) in changes {
            let ids = array(&change["accountsOff"]);
            if ids.is_empty() { off.remove(name); } else { off.insert(name.clone(), json!(ids)); }
        }
        let mut delegate_only = array(&s["mcpDelegateOnly"]).to_vec();
        let mut auto = array(&s["mcpAuto"]).to_vec();
        for (name, change) in changes {
            if let Some(only) = change["delegateOnly"].as_bool() {
                delegate_only.retain(|known| known != name.as_str());
                if only && !is_frugal(name) { delegate_only.push(json!(name)); }
            }
            if let Some(on) = change["auto"].as_bool() {
                auto.retain(|known| known != name.as_str());
                if on && !is_frugal(name) { auto.push(json!(name)); }
            }
            if change["delegateOnly"] == true { auto.retain(|known| known != name.as_str()); }
            else if change["auto"] == true { delegate_only.retain(|known| known != name.as_str()); }
        }
        delegate_only.retain(|name| !is_frugal(string(name)));
        auto.retain(|name| !is_frugal(string(name)) && !delegate_only.contains(name));
        object(&mut s).insert("mcpDelegateOnly".into(), json!(delegate_only));
        object(&mut s).insert("mcpAuto".into(), json!(auto));
        self.save(&s)?;
        if changes.values().all(|change| change.get("delegates").is_none() && change.get("kinds").is_none()) { return Ok(()); }
        let file = self.frugal_file();
        with_frugal_lock(&file, || {
            let mut data = read_strict(&file, json!({}))?;
            let mut names = array(&data["no_delegate_mcp"]).to_vec();
            let mut kinds = coalesce(&data["mcp_kinds"], json!({}));
            for (name, change) in changes {
                if let Some(allowed) = change.get("kinds") {
                    let allowed = array(allowed);
                    names.retain(|known| known != name.as_str());
                    object(&mut kinds).remove(name);
                    if allowed.is_empty() { names.push(json!(name)); }
                    else if !["claude", "codex", "grok", "opencode"].iter().all(|kind| allowed.contains(&json!(kind))) {
                        object(&mut kinds).insert(name.clone(), json!(allowed));
                    }
                } else if let Some(delegates) = change.get("delegates") {
                    names.retain(|known| known != name.as_str());
                    if delegates == false { names.push(json!(name)); }
                }
            }
            object(&mut data).insert("no_delegate_mcp".into(), json!(names));
            object(&mut data).insert("mcp_kinds".into(), kinds);
            write_json(&file, &data)
        })
    }
    pub fn mcp_global(&self) -> Value { coalesce(&self.load()["mcpGlobal"], json!([])) }
    pub fn set_mcp_global(&self, names: &Value) -> Result<()> { let mut s = self.load(); object(&mut s).insert("mcpGlobal".into(), names.clone()); self.save(&s) }
    // mcpTargets: each listed server's allowlist entries, by name, from the last `claude mcp list` that showed it.
    pub fn learn_mcp_targets(&self, learned: serde_json::Map<String, Value>) -> Result<()> {
        let mut s = self.load();
        let map = object(object(&mut s).entry("mcpTargets").or_insert_with(|| json!({})));
        if learned.iter().all(|(name, entries)| map.get(name) == Some(entries)) { return Ok(()); }
        map.extend(learned);
        self.save(&s)
    }
    // Claude accounts named as the Accounts panel shows them.
    pub fn labeled_accounts(&self) -> Vec<Value> {
        let s = self.load();
        self.claude_accounts().into_iter().map(|mut a| { a["name"] = coalesce(&s["labels"][string(&a["id"])], a["name"].clone()); a }).collect()
    }
    pub fn rename_mcp_scope(&self, kind: &str, from: &str, to: &str) -> Result<()> {
        if from.to_lowercase() == to.to_lowercase() { return Ok(()); }
        let old = json!({kind: from});
        let new = json!({kind: to});
        for field in ["mcpOff", "mcpOn"] {
            let names = self.scope_list(field, &old)?;
            if array(&names).is_empty() { continue; }
            let mut merged = array(&self.scope_list(field, &new)?).to_vec();
            for name in array(&names) { if !merged.contains(name) { merged.push(name.clone()); } }
            self.set_scope_list(field, &new, &json!(merged))?;
            self.set_scope_list(field, &old, &json!([]))?;
        }
        Ok(())
    }

    // The main account keeps .claude.json in the home folder, the others in their config folder.
    pub fn claude_json(&self, account: &Value) -> PathBuf {
        if account["id"] == MAIN { self.home.join(".claude.json") } else { Path::new(string(&account["configDir"])).join(".claude.json") }
    }

    fn signed_in_email(&mut self, account: &Value) -> Value {
        let file = self.claude_json(account);
        self.emails.entry(string(&account["id"]).to_owned()).or_insert_with(|| read_json(&file, json!({}))["oauthAccount"]["emailAddress"].clone()).clone()
    }
    pub fn clear_emails(&mut self) { self.emails.clear(); }

    pub fn snapshot(&mut self, at: f64) -> Value {
        let s = self.load();
        let mut list = self.claude_accounts();
        let frugal = self.frugal_accounts();
        for a in &mut list {
            let id = string(&a["id"]).to_owned();
            let signed_in = is_signed_in(a);
            a["name"] = coalesce(&s["labels"][&id], a["name"].clone());
            a["signedIn"] = json!(signed_in);
            a["email"] = if signed_in { self.signed_in_email(a) } else { Value::Null };
            a["plan"] = claude_plan(Path::new(string(&a["configDir"])));
            a["limits"] = s["readings"][&id].clone();
            a["caps"] = account_caps(&id, &s);
            a["capsApply"] = json!(self.caps_apply(&id));
            a["usedToday"] = frugal.iter().find(|e| e["id"] == id.as_str())
                .filter(|e| e["day"] == local_day(at) && e["used"].is_number()).map_or(json!(0), |e| e["used"].clone());
        }
        for i in 0..list.len() {
            let email = string(&list[i]["email"]).to_lowercase();
            list[i]["sameLogin"] = json!(list.iter().enumerate().filter(|(j, a)| *j != i && !email.is_empty() && string(&a["email"]).to_lowercase() == email).map(|(_, a)| a["name"].clone()).collect::<Vec<_>>());
        }
        let shared = shared_plans(&self.home);
        let others: Vec<Value> = self.frugal_accounts().iter().filter(|e| e["kind"] != "claude" && e["enabled"] != false && e["id"].is_string()).map(|e| {
            let id = string(&e["id"]);
            json!({"id": id, "name": coalesce(&s["labels"][id], json!(id.strip_prefix("oc-").unwrap_or(id))),
                "kind": listed_kind(e),
                "model": if e["model"].is_string() { e["model"].clone() } else { Value::Null },
                "models": account_models(e),
                "provider": e["provider"].clone(), "spendLimit": e["spend_limit"].clone(), "spendPeriod": e["spend_period"].clone(), "spend": e["spend"].clone(),
                "signedIn": e["kind"] == "api" || e["needs_login"] != true,
                "needsLogin": e["needs_login"] == true,
                "exhaustedUntil": if number(&e["exhausted_until"]) > at / 1000.0 { e["exhausted_until"].clone() } else { Value::Null },
                "benchReason": e["bench_reason"].clone(),
                "usedToday": if e["day"] == local_day(at) && e["used"].is_number() { e["used"].clone() } else { json!(0) },
                "limits": if e["kind"] == "codex" { codex_limits(&self.codex_home) } else { Value::Null },
                "plan": match e["kind"].as_str() {
                    Some("codex") => codex_plan(&self.codex_home),
                    Some("grok") => {
                        let home = e["home"].as_str().filter(|s| !s.is_empty()).map(PathBuf::from)
                            .or_else(|| std::env::var_os("GROK_HOME").filter(|s| !s.is_empty()).map(PathBuf::from))
                            .unwrap_or_else(|| self.home.join(".grok"));
                        grok_plan(&home)
                    }
                    Some("antigravity" | "api") => shared[id]["label"].as_str().map_or(Value::Null, |label| json!(label)),
                    _ => Value::Null,
                },
                "planSource": shared[id]["source"].clone(),
                "caps": account_caps(id, &s), "capsApply": self.caps_apply(id)})
        }).collect();
        json!({"primary": self.primary()["id"], "accounts": list, "others": others, "higgsfield": higgsfield_state(&self.home)})
    }

    pub fn rename_account(&self, id: &str, name: &Value) -> Result<bool> {
        let clean = slice_utf16(trim(string(name)), 24);
        if clean.is_empty() || !self.claude_accounts().iter().chain(self.frugal_accounts().iter()).any(|a| a["id"] == id) { return Ok(false); }
        let mut s = self.load();
        object(object(&mut s).entry("labels").or_insert_with(|| json!({}))).insert(id.into(), json!(clean));
        self.save(&s)?;
        Ok(true)
    }
    fn caps_apply(&self, id: &str) -> &'static str {
        match self.frugal_accounts().iter().find(|e| e["id"] == id) {
            None => "not-delegate",
            Some(e) if e["kind"] == "claude" || e["kind"] == "codex" => "ok",
            _ => "no-reading",
        }
    }
    fn cap_reading(&self, entry: &Value, settings: &Value) -> Value {
        if entry["kind"] == "codex" { codex_limits(&self.codex_home) } else { settings["readings"][string(&entry["id"])].clone() }
    }
    pub fn apply_account_caps(&self, id: &str, reading: &Value, at: f64) {
        if self.caps_apply(id) != "ok" { return; }
        let s = self.load();
        let file = self.frugal_file();
        let _ = with_frugal_lock(&file, || {
            let mut data = read_strict(&file, Value::Null)?;
            let Some(entry) = data["accounts"].as_array_mut().and_then(|a| a.iter_mut().find(|e| e["id"] == id)) else { return Ok(()); };
            let limits = if reading.is_null() { self.cap_reading(entry, &s) } else { reading.clone() };
            if limits.is_null() { return Ok(()); }
            let caps = account_caps(id, &s);
            // cap_until records the mark set by a cap, so only that one is lifted and frugal's own limit marks stay.
            if cap_exhausted_until(&limits, &caps, &Value::Null, at).is_null() {
                if entry["cap_until"].is_null() { return Ok(()); }
                let ours = number(&entry["exhausted_until"]) == number(&entry["cap_until"]);
                let fields = object(entry);
                if ours { fields.remove("exhausted_until"); }
                fields.remove("cap_until");
            } else {
                let until = cap_exhausted_until(&limits, &caps, &entry["exhausted_until"], at);
                if until.is_null() { return Ok(()); }
                entry["exhausted_until"] = until.clone();
                entry["cap_until"] = until;
            }
            write_json(&file, &data)
        }); // An unreadable accounts.json is left alone.
    }
    fn has_caps(&self) -> bool {
        let s = self.load();
        s["caps"].as_object().is_some_and(|caps| caps.keys().any(|id| { let c = account_caps(id, &s); cap_of(&c["fiveHour"]) < 100.0 || cap_of(&c["sevenDay"]) < 100.0 }))
    }
    pub fn apply_codex_caps(&self) {
        for e in self.frugal_accounts().iter().filter(|e| e["kind"] == "codex") { self.apply_account_caps(string(&e["id"]), &Value::Null, now()); }
    }
    pub fn set_account_cap(&self, id: &str, field: &str, value: &Value) -> Result<bool> {
        let n = number(value);
        if !matches!(field, "fiveHour" | "sevenDay") || self.caps_apply(id) != "ok" || !n.is_finite() { return Ok(false); }
        let n = ((n / 5.0 + 0.5).floor() * 5.0).clamp(0.0, 100.0);
        let mut s = self.load();
        let mut caps = account_caps(id, &s);
        caps[field] = json!(n);
        object(object(&mut s).entry("caps").or_insert_with(|| json!({}))).insert(id.into(), caps);
        self.save(&s)?;
        self.apply_account_caps(id, &Value::Null, now());
        Ok(true)
    }
    pub fn save_reading(&self, id: &str, meters: &Value, at: f64) -> Result<bool> {
        if !truthy(&meters["fiveHour"]) && !truthy(&meters["sevenDay"]) { return Ok(false); }
        let mut s = self.load();
        let previous = &s["readings"][id];
        let reading = json!({"fiveHour": coalesce(&meters["fiveHour"], previous["fiveHour"].clone()),
            "sevenDay": coalesce(&meters["sevenDay"], previous["sevenDay"].clone()), "at": at});
        object(object(&mut s).entry("readings").or_insert_with(|| json!({}))).insert(id.into(), reading.clone());
        self.save(&s)?;
        self.apply_account_caps(id, &reading, at);
        Ok(true)
    }

    pub fn prepare_account(&self, name: &Value) -> Result<Value> {
        let clean = slice_utf16(trim(string(name)), 40);
        let mut id = String::new();
        for c in clean.to_lowercase().chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() { id.push(c); }
            else if !id.ends_with('-') { id.push('-'); }
        }
        let id: String = id.trim_matches('-').chars().take(32).collect();
        if !valid_id(&id) { return Err(crate::i18n::t("error.account-name-letters", &[]).into()); }
        if self.claude_accounts().iter().chain(self.frugal_accounts().iter()).any(|a| a["id"] == id) { return Err(crate::i18n::t("error.account-exists", &[("id", &id)]).into()); }
        let dir = self.home.join(format!(".claude-{id}"));
        fs::create_dir_all(&dir)?;
        link_shared_dirs(&dir, &self.home.join(".claude"))?;
        Ok(json!({"id": id, "name": clean, "configDir": dir}))
    }
    pub fn finish_account(&self, account: &Value) -> Result<bool> {
        if !is_signed_in(account) { return Ok(false); }
        ensure_onboarded(Path::new(string(&account["configDir"])))?;
        let mut s = self.load();
        let mut list = array(&s["accounts"]).to_vec();
        list.push(account.clone());
        object(&mut s).insert("accounts".into(), json!(list));
        self.save(&s)?;
        let _ = join_frugal_pool(account, &self.frugal_file());
        let _ = self.apply_keep_transcripts();
        Ok(true)
    }
    pub fn remove_account(&mut self, id: &str) -> Result<bool> {
        let Some(a) = self.claude_accounts().into_iter().find(|a| a["id"] == id) else { return Ok(false); };
        if id == MAIN || !self.is_account_dir(&a["configDir"]) { return Ok(false); }
        let dir = Path::new(string(&a["configDir"]));
        if dir.exists() {
            if dir.join("projects").exists() { move_missing(&dir.join("projects"), &self.home.join(".claude/projects"))?; }
            remove_tree(dir)?;
        }
        leave_frugal_pool(id, &self.frugal_file())?;
        let mut s = self.load();
        let kept: Vec<Value> = array(&s["accounts"]).iter().filter(|a| a["id"] != id).cloned().collect();
        let map = object(&mut s);
        map.insert("accounts".into(), json!(kept));
        for key in ["labels", "readings", "caps"] { object(map.entry(key).or_insert_with(|| json!({}))).remove(id); }
        if map.get("primary").is_some_and(|p| p == id) { map.remove("primary"); }
        self.save(&s)?;
        self.emails.remove(id);
        Ok(true)
    }

    // The lock is held only to pick and save, never while /usage runs.
    pub fn refresh_readings(accounts: &Mutex<Self>, claude: &Path, env: &HashMap<String, String>, open: &HashSet<String>, only: Option<&str>) -> Result<bool> {
        let (stale, home) = {
            let mut a = accounts.lock().unwrap();
            a.clear_emails();
            let s = a.load();
            let stale: Vec<Value> = a.claude_accounts().into_iter().filter(|a| {
                let id = string(&a["id"]);
                id != MAIN && if let Some(only) = only.filter(|s| !s.is_empty()) { id == only } else { !open.contains(id) }
            }).filter(|a| now() - s["readings"][string(&a["id"])]["at"].as_f64().unwrap_or(0.0) >= FRESH_MS).collect();
            (stale, a.home.clone())
        };
        let home = &home;
        let results = thread::scope(|scope| {
            let jobs: Vec<_> = stale.iter().map(|a| scope.spawn(move || {
                let mut command = Command::new(claude);
                command.args(["-p", "/usage", "--no-session-persistence", "--output-format", "json"])
                    .env_clear().envs(env).env("CLAUDE_CONFIG_DIR", string(&a["configDir"])).current_dir(home);
                run(&mut command, Duration::from_secs(60)).ok().and_then(|out| serde_json::from_slice::<Value>(&out).ok())
                    .map(|v| parse_usage(string(&v["result"]), now()))
            })).collect();
            jobs.into_iter().map(|j| j.join().unwrap_or(None)).collect::<Vec<_>>()
        });
        let a = accounts.lock().unwrap();
        for (account, reading) in stale.iter().zip(results) {
            if let Some(reading) = reading { let _ = a.save_reading(string(&account["id"]), &reading, now()); }
        }
        Ok(!stale.is_empty())
    }
}

// Claude Code checks remote servers only against serverUrl entries once there is one, and stdio servers only against serverCommand
// entries, and those are the only ones that match claude.ai connectors and plugin servers (tested 2026-11-15). A name never listed falls back to serverName.
pub fn is_frugal(name: &str) -> bool { name.starts_with("plugin:frugal:") }
fn mcp_entries(s: &Value, name: &Value, config: Option<&Value>) -> Vec<Value> {
    let mut entries = array(&s["mcpTargets"][string(name)]).to_vec();
    if let Some(entry) = config.and_then(|config| {
        let transport = config["type"].as_str().unwrap_or(if config.get("command").is_some() { "stdio" } else { "" });
        mcp_entry(transport, config)
    }) {
        if !entries.contains(&entry) { entries.push(entry); }
    }
    if entries.is_empty() { entries.push(json!({"serverName": name})); }
    entries
}
pub fn mcp_entry(transport: &str, config: &Value) -> Option<Value> {
    if transport == "stdio" {
        let mut command = vec![config["command"].as_str()?.to_owned()];
        command.extend(array(&config["args"]).iter().filter_map(|arg| arg.as_str().map(str::to_owned)));
        Some(json!({"serverCommand": command}))
    } else { Some(json!({"serverUrl": config["url"].as_str()?})) }
}

fn slice_utf16(s: &str, count: usize) -> String { String::from_utf16_lossy(&s.encode_utf16().take(count).collect::<Vec<_>>()) }
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(|v| if v.is_null() { String::new() } else { js_string(v) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        _ => v.to_string(),
    }
}
fn number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0, Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let s = trim(s);
            if s.is_empty() { return 0.0; }
            for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
                if s.to_ascii_lowercase().starts_with(prefix) { return u64::from_str_radix(&s[2..], radix).map_or(f64::NAN, |n| n as f64); }
            }
            s.parse().unwrap_or(f64::NAN)
        }
        Value::Array(_) => number(&json!(js_string(v))),
        _ => f64::NAN,
    }
}

fn cap_of(v: &Value) -> f64 { v.as_f64().filter(|n| n.is_finite() && (0.0..=100.0).contains(n)).unwrap_or(100.0) }
fn account_caps(id: &str, s: &Value) -> Value { json!({"fiveHour": cap_of(&s["caps"][id]["fiveHour"]), "sevenDay": cap_of(&s["caps"][id]["sevenDay"])}) }

pub fn cap_exhausted_until(reading: &Value, caps: &Value, previous: &Value, at: f64) -> Value {
    let mut until: Option<f64> = None;
    for field in ["fiveHour", "sevenDay"] {
        let window = &reading[field];
        if !window["pct"].as_f64().is_some_and(|n| n.is_finite() && n >= cap_of(&caps[field])) { continue; }
        let reset = reset_unix(&window["resetsAt"], at);
        until = Some(until.map_or(reset, |old| old.max(reset)));
    }
    until.filter(|n| *n > previous.as_f64().unwrap_or(0.0)).map_or(Value::Null, |n| json!(n))
}

// frugal's installPath and version in a Claude config directory, or null.
pub fn frugal_install(config_dir: &Path) -> Value {
    read_json(&config_dir.join("plugins/installed_plugins.json"), json!({}))["plugins"]["frugal@frugal"][0].clone()
}
pub fn frugal_dir(config_dir: &Path) -> Option<PathBuf> {
    Some(PathBuf::from(frugal_install(config_dir)["installPath"].as_str()?)).filter(|dir| dir.is_dir())
}
// Logging out leaves .credentials.json with an empty accessToken.
pub(crate) fn has_claude_token(dir: &Path) -> bool { read_json(&dir.join(".credentials.json"), json!({}))["claudeAiOauth"]["accessToken"].as_str().is_some_and(|token| !token.is_empty()) }
fn is_signed_in(a: &Value) -> bool { has_claude_token(Path::new(string(&a["configDir"]))) }

// A plan as its provider names it: "pro" is Pro, and a Max tier keeps its size, as in Max 5x or Max 20x.
fn plan_name(kind: &str, tier: &str) -> Value {
    let mut chars = kind.chars();
    let Some(first) = chars.next() else { return Value::Null };
    let size = ["20x", "5x"].into_iter().find(|size| tier.ends_with(&format!("_{size}")));
    json!([first.to_uppercase().collect::<String>() + chars.as_str(), size.unwrap_or_default().to_owned()].join(" ").trim_end())
}
// The Claude plan of the last sign-in in a config directory, kept after a sign-out; null when unknown.
fn claude_plan(dir: &Path) -> Value {
    let oauth = &read_json(&dir.join(".credentials.json"), json!({}))["claudeAiOauth"];
    plan_name(oauth["subscriptionType"].as_str().unwrap_or_default(), oauth["rateLimitTier"].as_str().unwrap_or_default())
}
// The ChatGPT plan in Codex's sign-in token (auth.json); null for an API key or no sign-in.
fn codex_plan(home: &Path) -> Value {
    use base64::Engine;
    let token = read_json(&home.join("auth.json"), json!({}))["tokens"]["id_token"].clone();
    let claims = token.as_str().and_then(|token| token.split('.').nth(1))
        .and_then(|payload| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()).unwrap_or_default();
    plan_name(claims["https://api.openai.com/auth"]["chatgpt_plan_type"].as_str().unwrap_or_default(), "")
}

fn grok_plan(home: &Path) -> Value {
    let cache = read_json(&home.join("settings_cache.json"), Value::Null);
    let payload = cache["payload"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or_default();
    let settings = &payload["settings"];
    settings["subscription_tier_display"].as_str().filter(|s| !s.is_empty())
        .or_else(|| settings["subscription_tier"].as_str().filter(|s| !s.is_empty()))
        .map_or(Value::Null, |tier| json!(tier))
}

// Plans the frugal plugin found for accounts whose sign-in names none, by account id; empty when missing or malformed.
fn shared_plans(home: &Path) -> Value { read_json(&home.join(".frugal/plans.json"), json!({})) }

pub fn ensure_onboarded(dir: &Path) -> Result<()> {
    let file = dir.join(".claude.json");
    let mut config = read_strict(&file, json!({}))?;
    if config["hasCompletedOnboarding"] != true { object(&mut config).insert("hasCompletedOnboarding".into(), json!(true)); write_json(&file, &config)?; }
    Ok(())
}

fn with_frugal_lock<T>(file: &Path, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let lock = file.parent().ok_or_else(|| crate::i18n::t("error.no-parent-folder", &[]))?.join("files.lock");
    fs::create_dir_all(lock.parent().unwrap())?;
    let mut handle = None;
    for _ in 0..500 {
        match fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(file) => { handle = Some(file); break; },
            Err(_) => {
                if fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(10)) { let _ = fs::remove_file(&lock); }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let result = work();
    if handle.is_some() { drop(handle); let _ = fs::remove_file(lock); }
    result
}

fn join_frugal_pool(a: &Value, file: &Path) -> Result<()> {
    with_frugal_lock(file, || {
        let mut data = read_strict(file, json!({"accounts": []}))?;
        let mut entries = array(&data["accounts"]).to_vec();
        if !data["accounts"].is_null() && !data["accounts"].is_array() { return Err(crate::i18n::t("error.invalid-accounts-list", &[]).into()); }
        entries.push(json!({"id": a["id"], "kind": "claude", "enabled": true, "used": 0, "day": "", "config_dir": a["configDir"]}));
        object(&mut data).insert("accounts".into(), json!(entries));
        write_json(file, &data)
    })
}
// The plugin's delegation order; `order` is kept in recommended mode so custom mode restores it.
// A mode switch keeps the saved order: the list on screen is then the other mode's ranking.
fn set_frugal_order(file: &Path, mode: &str, ids: &Value) -> Result<bool> {
    if !matches!(mode, "recommended" | "custom") || !ids.is_array() { return Ok(false); }
    with_frugal_lock(file, || {
        let mut data = read_strict(file, Value::Null)?;
        let switching = data["order_mode"].as_str() != Some(mode) && !array(&data["order"]).is_empty();
        let known = array(&data["accounts"]);
        let mut order: Vec<Value> = Vec::new();
        for id in array(ids) { if id.is_string() && !order.contains(id) && known.iter().any(|e| e["id"] == *id) { order.push(id.clone()); } }
        let map = object(&mut data);
        map.insert("order_mode".into(), json!(mode));
        if !switching { map.insert("order".into(), json!(order)); }
        write_json(file, &data)?;
        Ok(true)
    })
}
fn leave_frugal_pool(id: &str, file: &Path) -> Result<()> {
    with_frugal_lock(file, || {
        let mut data = read_strict(file, Value::Null)?;
        let entries = array(&data["accounts"]);
        if !data["accounts"].is_null() && !data["accounts"].is_array() { return Err(crate::i18n::t("error.invalid-accounts-list", &[]).into()); }
        let kept: Vec<Value> = entries.iter().filter(|e| !(e["kind"] == "claude" && e["id"] == id)).cloned().collect();
        if kept.len() != entries.len() { data["accounts"] = json!(kept); write_json(file, &data)?; }
        Ok(())
    })
}

// Junctions are directory reparse points on Windows; never descend into them during moves or deletes.
fn remove_link(path: &Path, meta: &fs::Metadata) -> Result<()> {
    #[cfg(windows)]
    { use std::os::windows::fs::FileTypeExt; if meta.file_type().is_symlink_dir() { fs::remove_dir(path)?; } else { fs::remove_file(path)?; } }
    #[cfg(not(windows))]
    { let _ = meta; fs::remove_file(path)?; }
    Ok(())
}
fn remove_tree(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_symlink() { remove_link(&entry.path(), &meta)?; }
        else if meta.is_dir() { remove_tree(&entry.path())?; }
        else { fs::remove_file(entry.path())?; }
    }
    fs::remove_dir(dir)?;
    Ok(())
}
fn move_missing(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_symlink() { continue; }
        let target = to.join(entry.file_name());
        if !target.exists() { fs::rename(entry.path(), target)?; }
        else if meta.is_dir() { move_missing(&entry.path(), &target)?; }
    }
    Ok(())
}

fn make_junction(link: &Path, source: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        // PowerShell's native Junction support needs no symlink privilege. Paths are data, never shell text.
        let mut command = Command::new("powershell.exe");
        let source = source.to_string_lossy();
        let source = if let Some(unc) = source.strip_prefix("\\\\?\\UNC\\") { format!("\\\\{unc}") }
            else { source.strip_prefix("\\\\?\\").unwrap_or(&source).to_owned() };
        command.args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:DECK_JUNCTION -Target $env:DECK_SOURCE | Out-Null"])
            .env("DECK_JUNCTION", link).env("DECK_SOURCE", source);
        run(&mut command, Duration::from_secs(60))?;
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(source, link)?;
    Ok(())
}

const SHARED_DIRS: [&str; 2] = ["projects", "file-history"];

// A new account folder shares the main account's transcripts and file history from the start.
fn link_shared_dirs(account: &Path, main: &Path) -> Result<()> {
    for name in SHARED_DIRS {
        fs::create_dir_all(main.join(name))?;
        let link = account.join(name);
        if fs::symlink_metadata(&link).is_err() { make_junction(&link, &fs::canonicalize(main.join(name))?)?; }
    }
    Ok(())
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::{Foundation::CloseHandle, System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION}};
    // SAFETY: the handle is closed before returning and `code` is a valid out pointer.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false; };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(process, &mut code).map_or(true, |()| code == 259);
        let _ = CloseHandle(process);
        alive
    }
}
#[cfg(not(windows))]
fn pid_alive(pid: u32) -> bool { Path::new(&format!("/proc/{pid}")).exists() }

fn has_live_session(account: &Path) -> bool {
    fs::read_dir(account.join("sessions")).into_iter().flatten().flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str::<Value>(&fs::read_to_string(e.path()).ok()?).ok())
        .any(|s| s["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).is_some_and(pid_alive))
}

fn same_bytes(a: &Path, b: &Path) -> Result<bool> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() { return Ok(false); }
    let (mut a, mut b) = (BufReader::new(fs::File::open(a)?), BufReader::new(fs::File::open(b)?));
    let (mut x, mut y) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 { return Ok(true); }
        b.read_exact(&mut y[..n]).map_err(|_| "short read")?;
        if x[..n] != y[..n] { return Ok(false); }
    }
}

fn back_up(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
    fs::rename(from, to)?;
    Ok(())
}

// Folds `here` into `there` (the main account's folder). `backup` receives differing copies. Nothing is overwritten.
fn unify_tree(here: &Path, there: &Path, backup: &Path) -> Result<()> {
    for entry in fs::read_dir(here)? {
        let entry = entry?;
        let (path, name) = (entry.path(), entry.file_name());
        let meta = fs::symlink_metadata(&path)?;
        let target = there.join(&name);
        if meta.is_symlink() { remove_link(&path, &meta)?; continue; }
        let existing = fs::symlink_metadata(&target).ok();
        if existing.is_none() { fs::rename(&path, &target)?; continue; }
        let existing = existing.unwrap();
        if meta.is_dir() {
            if existing.is_dir() && !existing.is_symlink() {
                unify_tree(&path, &target, &backup.join(&name))?;
                let _ = fs::remove_dir(&path);
            } else { back_up(&path, &backup.join(&name))?; }
        } else if existing.is_dir() { back_up(&path, &backup.join(&name))?; }
        else if crate::index::same_transcript(&path.to_string_lossy(), &target.to_string_lossy()) || same_bytes(&path, &target)? { fs::remove_file(&path)?; }
        else if name == "MEMORY.md" {
            let (mine, main) = (fs::read_to_string(&path)?, fs::read_to_string(&target)?);
            let known: HashSet<&str> = main.lines().map(str::trim_end).collect();
            let extra: Vec<&str> = mine.lines().map(str::trim_end).filter(|l| !l.trim().is_empty() && !known.contains(l)).collect();
            if !extra.is_empty() {
                let mut out = fs::OpenOptions::new().append(true).open(&target)?;
                write!(out, "{}{}\n", if main.is_empty() || main.ends_with('\n') { "" } else { "\n" }, extra.join("\n"))?;
            }
            fs::remove_file(&path)?;
        } else { back_up(&path, &backup.join(&name))?; }
    }
    Ok(())
}

// Moves a side account's projects and file-history into the main account's and leaves junctions in their place.
// Skipped while any of its sessions has a live process; a failure leaves what is left in place for the next start.
pub fn unify_account_dirs(account_dir: &Path, main_dir: &Path) -> Result<()> {
    if !account_dir.is_dir() || fs::canonicalize(account_dir)? == fs::canonicalize(main_dir).unwrap_or_default() || has_live_session(account_dir) { return Ok(()); }
    let home = main_dir.parent().ok_or("no home folder")?;
    let backup = home.join(".frugal-deck/backups/unify").join(account_dir.file_name().ok_or("no account folder name")?);
    for name in SHARED_DIRS {
        let (here, there) = (account_dir.join(name), main_dir.join(name));
        fs::create_dir_all(&there)?;
        let meta = fs::symlink_metadata(&here);
        if meta.as_ref().is_ok_and(|m| m.is_symlink()) { continue; }
        if meta.is_ok() {
            if !meta.is_ok_and(|m| m.is_dir()) { continue; }
            unify_tree(&here, &there, &backup.join(name))?;
            remove_empty_dirs(&here)?;
            fs::remove_dir(&here)?;
        }
        if let Err(error) = make_junction(&here, &fs::canonicalize(&there)?) { let _ = fs::create_dir_all(&here); return Err(error); }
    }
    Ok(())
}
// Removes the empty folders below `dir`; the caller's remove_dir of `dir` itself fails while any file is left.
fn remove_empty_dirs(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if fs::symlink_metadata(&path)?.is_dir() {
            remove_empty_dirs(&path)?;
            if path.read_dir()?.next().is_none() { fs::remove_dir(&path)?; }
        }
    }
    Ok(())
}

pub fn share_transcript(file: &Path, dir: &Path) -> Result<()> {
    let parent = file.parent().ok_or_else(|| crate::i18n::t("error.no-project-folder", &[]))?;
    let source = fs::canonicalize(parent)?;
    let projects = dir.join("projects");
    let target = projects.join(parent.file_name().ok_or_else(|| crate::i18n::t("error.no-project-name", &[]))?);
    fs::create_dir_all(&projects)?;
    if !target.exists() { return make_junction(&target, &source); }
    if fs::canonicalize(&target)?.to_string_lossy().to_lowercase() == source.to_string_lossy().to_lowercase() { return Ok(()); }
    let link = target.join(file.file_name().ok_or_else(|| crate::i18n::t("error.no-transcript-name", &[]))?);
    if !link.exists() { fs::hard_link(file, link)?; }
    Ok(())
}

// Claude Code asks whose session it is when one resumes on another account (--allow-account-switch only works with --print).
// The Deck switches accounts on purpose, so the account it resumes on is recorded as the session's owner first.
pub fn claim_transcript(file: &Path, claude_json: &Path) -> Result<()> {
    let oauth = read_json(claude_json, json!({}))["oauthAccount"].clone();
    let (Some(account), Some(organization)) = (oauth["accountUuid"].as_str(), oauth["organizationUuid"].as_str()) else { return Ok(()) };
    let text = fs::read_to_string(file)?;
    let owner = text.lines().rev().filter(|line| line.contains("\"session-owner\"")).filter_map(|line| serde_json::from_str::<Value>(line).ok()).find(|row| row["type"] == "session-owner");
    if owner.as_ref().map_or(true, |row| row["accountUuid"] == account) { return Ok(()); }
    let session = file.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let row = json!({ "type": "session-owner", "accountUuid": account, "organizationUuid": organization, "via": "login", "sessionId": session });
    let mut out = fs::OpenOptions::new().append(true).open(file)?;
    write!(out, "{}{row}\n", if text.is_empty() || text.ends_with('\n') { "" } else { "\n" })?;
    Ok(())
}

fn names(dir: &Path) -> Vec<String> {
    let mut entries: Vec<String> = fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    entries.sort(); entries.reverse(); entries
}
fn newest_rollout(dir: &Path) -> Option<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("rollout-") && name.ends_with(".jsonl") { files.push((entry.metadata().ok()?.modified().ok()?, entry.path())); }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.first().map(|(_, p)| p.clone())
}
pub fn codex_limits(home: &Path) -> Value {
    let read = || -> Result<Value> {
        let sessions = home.join("sessions");
        let mut file = None;
        'years: for y in names(&sessions) { for m in names(&sessions.join(&y)) { for d in names(&sessions.join(&y).join(&m)) {
            file = newest_rollout(&sessions.join(&y).join(&m).join(d));
            if file.is_some() { break 'years; }
        } } }
        let Some(file) = file else { return Ok(Value::Null); };
        let at = fs::metadata(&file)?.modified()?.duration_since(UNIX_EPOCH)?.as_secs_f64() * 1000.0;
        let mut limits = Value::Null;
        for line in fs::read_to_string(file)?.lines().filter(|s| s.contains("\"rate_limits\"")) {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                let candidate = coalesce(&v["payload"]["rate_limits"], v["rate_limits"].clone());
                if !candidate.is_null() { limits = candidate; }
            }
        }
        if !truthy(&limits) { return Ok(Value::Null); }
        let mut result = json!({"fiveHour": null, "sevenDay": null, "at": at});
        for key in ["primary", "secondary"] {
            let window = &limits[key];
            let field = if window["window_minutes"] == 300 { "fiveHour" } else if window["window_minutes"] == 10080 { "sevenDay" } else { continue; };
            result[field] = json!({"pct": window.get("used_percent").map_or(f64::NAN, number), "resetsAt": if window["resets_at"].is_number() { window["resets_at"].clone() } else { Value::Null }});
        }
        Ok(result)
    };
    read().unwrap_or(Value::Null)
}

// UCRT's local-time conversion follows the Windows time zone, including DST, like JavaScript Date.
#[repr(C)]
#[derive(Default)]
struct Tm { sec: i32, min: i32, hour: i32, day: i32, month: i32, year: i32, weekday: i32, yearday: i32, dst: i32 }
unsafe extern "C" {
    fn _localtime64_s(out: *mut Tm, time: *const i64) -> i32;
    fn _mktime64(time: *mut Tm) -> i64;
    fn _mkgmtime64(time: *mut Tm) -> i64;
}
fn local_time(at: f64) -> Tm { let mut t = Tm::default(); unsafe { _localtime64_s(&mut t, &((at / 1000.0).floor() as i64)); } t }
fn local_stamp(year: i32, month: i32, day: i32, hour: i32, min: i32) -> i64 {
    unsafe { _mktime64(&mut Tm { year: year - 1900, month, day, hour, min, dst: -1, ..Tm::default() }) }
}
fn local_day(at: f64) -> String { let t = local_time(at); format!("{:04}-{:02}-{:02}", t.year + 1900, t.month + 1, t.day) }
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
fn digits<'a>(text: &mut &'a str, min: usize, max: usize) -> Option<i32> {
    let len = text.bytes().take(max).take_while(u8::is_ascii_digit).count();
    if len < min { return None; }
    let n = text[..len].parse().ok()?; *text = &text[len..]; Some(n)
}
fn parse_reset(text: &str, at: f64) -> Value {
    let read = || -> Option<i64> {
        let month = MONTHS.iter().position(|m| text.starts_with(m))? as i32;
        let mut rest = text.get(3..)?.strip_prefix(' ')?;
        let day = digits(&mut rest, 1, 2)?;
        rest = rest.strip_prefix(", ")?;
        let mut hour = digits(&mut rest, 1, 2)? % 12;
        let min = if let Some(r) = rest.strip_prefix(':') { rest = r; digits(&mut rest, 2, 2)? } else { 0 };
        if rest.starts_with("pm") { hour += 12; } else if !rest.starts_with("am") { return None; }
        let year = local_time(at).year + 1900;
        let mut reset = local_stamp(year, month, day, hour, min);
        if (reset as f64) < at / 1000.0 - 86400.0 {
            let t = local_time(reset as f64 * 1000.0);
            reset = local_stamp(t.year + 1901, t.month, t.day, t.hour, t.min);
        }
        Some(reset)
    };
    read().map_or(Value::Null, |n| json!(n))
}
pub fn parse_usage(text: &str, at: f64) -> Value {
    let read = |label: &str| -> Value {
        for line in text.lines() {
            let Some(rest) = line.strip_prefix(label).and_then(|s| s.strip_prefix(':')) else { continue; };
            let mut rest = rest.trim_start_matches(crate::index::whitespace);
            let Some(pct) = digits(&mut rest, 1, usize::MAX) else { continue; };
            let Some(rest) = rest.strip_prefix("% used") else { continue; };
            if rest.is_empty() { return json!({"pct": pct, "resetsAt": null}); }
            if let Some((_, reset)) = rest.split_once("resets ").filter(|(_, s)| !s.is_empty()) {
                return json!({"pct": pct, "resetsAt": parse_reset(reset, at)});
            }
        }
        Value::Null
    };
    json!({"fiveHour": read("Current session"), "sevenDay": read("Current week (all models)")})
}

fn reset_unix(value: &Value, at: f64) -> f64 {
    let fallback = (at / 1000.0).floor() + 3600.0;
    if value.is_null() || value == "" { return fallback; }
    if let Some(n) = value.as_f64().filter(|n| n.is_finite()) { return (if n > 1e12 { n / 1000.0 } else { n }).floor(); }
    let parse = || -> Option<f64> {
        let mut rest = value.as_str()?;
        let year = digits(&mut rest, 4, 4)?;
        rest = rest.strip_prefix('-')?; let month = digits(&mut rest, 2, 2)?;
        rest = rest.strip_prefix('-')?; let day = digits(&mut rest, 2, 2)?;
        let date_only = rest.is_empty();
        let (mut hour, mut min, mut sec) = (0, 0, 0);
        if !date_only {
            rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
            hour = digits(&mut rest, 2, 2)?;
            rest = rest.strip_prefix(':')?; min = digits(&mut rest, 2, 2)?;
            if let Some(r) = rest.strip_prefix(':') { rest = r; sec = digits(&mut rest, 2, 2)?; }
            if let Some(r) = rest.strip_prefix('.') { rest = r; let len = rest.bytes().take_while(u8::is_ascii_digit).count(); if len == 0 { return None; } rest = &rest[len..]; }
        }
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 24 || min > 59 || sec > 59 { return None; }
        let mut tm = Tm { year: year - 1900, month: month - 1, day, hour, min, sec, dst: -1, ..Tm::default() };
        if !date_only && rest.is_empty() { return Some(unsafe { _mktime64(&mut tm) } as f64); }
        let mut offset = 0;
        if !rest.is_empty() && rest != "Z" {
            let sign = if rest.starts_with('+') { 1 } else if rest.starts_with('-') { -1 } else { return None; };
            rest = &rest[1..]; let h = digits(&mut rest, 2, 2)?;
            rest = rest.strip_prefix(':').unwrap_or(rest); let m = digits(&mut rest, 2, 2)?;
            if !rest.is_empty() || h > 23 || m > 59 { return None; }
            offset = sign * (h * 3600 + m * 60);
        }
        Some(unsafe { _mkgmtime64(&mut tm) } as f64 - offset as f64)
    };
    parse().unwrap_or(fallback)
}

// execFile's bounded output and timeout: drain both pipes concurrently so a full pipe never deadlocks the child.
pub fn run(command: &mut Command, timeout: Duration) -> Result<Vec<u8>> {
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let overflow = Arc::new(AtomicBool::new(false));
    let reader = |pipe: Box<dyn Read + Send>| {
        let overflow = overflow.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe.take(1024 * 1024 + 1).read_to_end(&mut bytes);
            if bytes.len() > 1024 * 1024 { overflow.store(true, Ordering::Relaxed); }
            result.map(|_| bytes)
        })
    };
    let stdout = reader(Box::new(child.stdout.take().unwrap()));
    let stderr = reader(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    let status = loop {
        if start.elapsed() >= timeout || overflow.load(Ordering::Relaxed) { let _ = child.kill(); break child.wait(); }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(e) => { let _ = child.kill(); let _ = child.wait(); break Err(e); }
        }
    };
    let out = stdout.join().map_err(|_| "stdout reader failed")??;
    let err = stderr.join().map_err(|_| "stderr reader failed")??;
    if start.elapsed() >= timeout { return Err(crate::i18n::t("error.command-timed-out", &[]).into()); }
    if overflow.load(Ordering::Relaxed) { return Err(crate::i18n::t("error.command-max-buffer-exceeded", &[]).into()); }
    if !status?.success() { return Err(String::from_utf8_lossy(&err).into_owned().into()); }
    Ok(out)
}

fn cli_lines(app: &AppHandle, command: &mut Command, stdin: Option<String>, timeout: Duration) -> Result<Value> {
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let mut child = command.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let secret = Arc::new(stdin.unwrap_or_default());
    let overflow = Arc::new(AtomicBool::new(false));
    let reader = |pipe: Box<dyn Read + Send>| {
        let (app, secret, overflow) = (app.clone(), secret.clone(), overflow.clone());
        thread::spawn(move || -> std::io::Result<String> {
            let mut last = String::new();
            let mut bytes = 0;
            for line in BufReader::new(pipe.take(1024 * 1024 + 1)).lines() {
                let line = line?;
                bytes += line.len() + 1;
                if bytes > 1024 * 1024 { overflow.store(true, Ordering::Relaxed); break; }
                last = if secret.is_empty() { line } else { line.replace(secret.trim_end(), "[redacted]") };
                let _ = app.emit("account-cli-line", [&last]);
            }
            Ok(last)
        })
    };
    let stdout = reader(Box::new(child.stdout.take().unwrap()));
    let stderr = reader(Box::new(child.stderr.take().unwrap()));
    let input = child.stdin.take().map(|mut pipe| pipe.write_all(secret.as_bytes())).transpose();
    let start = Instant::now();
    let status = loop {
        if input.is_err() || start.elapsed() >= timeout || overflow.load(Ordering::Relaxed) {
            let _ = child.kill(); break child.wait();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => { let _ = child.kill(); let _ = child.wait(); break Err(error); },
        }
    };
    let last = stdout.join().map_err(|_| "stdout reader failed")??;
    stderr.join().map_err(|_| "stderr reader failed")??;
    input?;
    if start.elapsed() >= timeout { return Err(crate::i18n::t("error.command-timed-out", &[]).into()); }
    if overflow.load(Ordering::Relaxed) { return Err(crate::i18n::t("error.command-max-buffer-exceeded", &[]).into()); }
    Ok(json!({"code": status?.code().unwrap_or(1), "last": last}))
}

#[cfg(test)]
fn valid_cli_args(args: &[String], stdin: Option<&str>) -> bool { valid_cli_args_with(args, stdin, &[]) }

// A new account needs a valid id; commands on an account also take any id already in accounts.json, whatever its shape.
fn valid_cli_args_with(args: &[String], stdin: Option<&str>, stored: &[String]) -> bool {
    let known = |id: &String| valid_id(id) || stored.contains(id);
    let valid = match args.first().map(String::as_str) {
        Some("add") if args.len() >= 3 && valid_id(&args[2]) => match args[1].as_str() {
            "claude" | "codex" | "grok" => args.len() == 3 && stdin.is_none(),
            "opencode" => args.len() == 4 && stdin.is_none() && valid_opencode_model(&args[3]),
            "antigravity" => matches!(&args[3..], [] | [_]) && args[3..].iter().all(|a| a == "--paid") && stdin.is_none(),
            // --paid only for Google, which trains on free-tier API traffic.
            "api" => valid_key(stdin) && match &args[3..] {
                [provider, model, rest @ ..] => cli_word(provider) && cli_word(model) && match rest.strip_suffix(&["--paid".to_owned()]) {
                    Some(rest) => provider == "google" && valid_limit(rest),
                    None => valid_limit(rest),
                },
                _ => false,
            },
            _ => false,
        },
        Some("status" | "login-command" | "remove") => args.len() == 2 && known(&args[1]) && stdin.is_none(),
        Some("providers") => args.len() == 1 && stdin.is_none(),
        Some("training") => stdin.is_none() && match &args[1..] {
            [] => true,
            [mode] => mode == "off" || mode == "all",
            [mode, ids @ ..] => mode == "some" && ids.len() <= 200 && ids.iter().all(known),
        },
        Some("limit") => stdin.is_none() && match &args[1..] {
            [id, off] => known(id) && off == "off",
            [id, usd, period] => known(id) && valid_usd(usd) && valid_period(period),
            _ => false,
        },
        _ => false,
    };
    valid && args.iter().all(|s| !s.contains('\0'))
}

// An OpenCode model id: provider/model, no flag, whitespace or control characters.
fn valid_opencode_model(model: &str) -> bool {
    model.len() <= 200 && !model.starts_with('-') && !model.chars().any(|c| c.is_whitespace() || c.is_control())
        && model.split_once('/').is_some_and(|(provider, name)| !provider.is_empty() && !name.is_empty())
}

// `opencode models` prints one provider/model per line; anything else (blank lines, notices) is skipped, duplicates dropped.
fn parse_opencode_models(output: &str) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for line in output.lines().map(str::trim) {
        if valid_opencode_model(line) && !models.iter().any(|m| m == line) { models.push(line.to_owned()); }
    }
    models
}

// frugal stores an OpenRouter or DeepSeek key as an `api` account of that provider, and its delegation, order and spend read that shape.
// Deck lists those accounts under their own kind and leaves the stored entry as frugal wrote it, so the key, the account's place in the order and delegation stay intact.
fn listed_kind(entry: &Value) -> String {
    match (entry["kind"].as_str(), entry["provider"].as_str()) {
        (Some("api"), Some(provider @ ("openrouter" | "deepseek"))) => provider.to_owned(),
        _ if entry["kind"].is_null() => String::new(),
        _ => js_string(&entry["kind"]),
    }
}

// The models on an account: `models`, or the single `model` of an account added before the list existed.
fn account_models(entry: &Value) -> Vec<Value> {
    let listed: Vec<Value> = array(&entry["models"]).iter().filter(|m| m.is_string()).cloned().collect();
    if !listed.is_empty() { listed } else if entry["model"].is_string() { vec![entry["model"].clone()] } else { vec![] }
}

// An API key on one stdin line.
fn valid_key(stdin: Option<&str>) -> bool {
    stdin.is_some_and(|s| !s.trim().is_empty() && s.len() <= 4097 && !s.strip_suffix('\n').unwrap_or(s).contains(['\r', '\n', '\0']))
}
// A provider or model id: no flag, whitespace or control characters.
fn cli_word(s: &str) -> bool { !s.is_empty() && s.len() <= 200 && !s.starts_with('-') && !s.chars().any(|c| c.is_whitespace() || c.is_control()) }
fn valid_usd(s: &str) -> bool { !s.starts_with(['-', '+']) && s.parse::<f64>().is_ok_and(|n| n.is_finite() && n >= 0.0) }
fn valid_period(s: &str) -> bool { matches!(s, "day" | "week" | "month" | "quarter" | "year") }
fn valid_limit(rest: &[String]) -> bool { match rest { [] => true, [flag, usd, period] => flag == "--limit" && valid_usd(usd) && valid_period(period), _ => false } }

fn frugal_plugin_root(app: &AppHandle) -> Result<PathBuf> {
    let accounts = app.state::<Mutex<Accounts>>();
    let a = accounts.lock().unwrap();
    a.chat_frugal_dir(&a.primary()).ok_or_else(|| crate::i18n::t("error.install-frugal-first", &[]).into())
}

fn frugal_script(app: &AppHandle) -> Result<PathBuf> {
    Ok(frugal_plugin_root(app)?.join("accounts/server.py"))
}

// Frugal plugin settings: `hooks/settings.py list --json` and `set <key> <value>`.
// A per-project setting (protect_tests) is read and written in that project's folder, which must be an existing absolute folder.
fn settings_folder(folder: Option<String>) -> Result<Option<PathBuf>> {
    let Some(folder) = folder else { return Ok(None) };
    let path = PathBuf::from(&folder);
    if folder.is_empty() || !valid_setting_value(&folder) || !path.is_absolute() || !path.is_dir() {
        return Err(crate::i18n::t("error.invalid-request", &[]).into());
    }
    Ok(Some(path))
}

fn settings_command(script: PathBuf, args: &[&str], folder: Option<PathBuf>) -> Command {
    let mut command = Command::new("python");
    command.arg("-u").arg(script).args(args);
    // The folder is a project the user may not trust: Windows would run a git.exe kept in it ahead of the real one.
    if let Some(folder) = folder { command.current_dir(folder).env("NoDefaultCurrentDirectoryInExePath", "1"); }
    command
}

#[tauri::command]
pub async fn frugal_settings_list(app: AppHandle, folder: Option<String>) -> std::result::Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || { (|| -> Result<Value> {
        let folder = settings_folder(folder)?;
        let Ok(root) = frugal_plugin_root(&app) else {
            return Ok(json!({ "supported": false, "reason": "not-installed", "items": [] }));
        };
        let script = root.join("hooks/settings.py");
        if !script.is_file() {
            return Ok(json!({ "supported": false, "reason": "update-required", "items": [] }));
        }
        let out = run(&mut settings_command(script, &["list", "--json"], folder), Duration::from_secs(15))?;
        let data: Value = serde_json::from_slice(&out)?;
        if !data["items"].is_array() {
            return Err(crate::i18n::t("error.invalid-request", &[]).into());
        }
        Ok(data)
    })().map_err(|e| e.to_string().trim().to_string()) }).await.map_err(|e| e.to_string())?
}

fn valid_setting_value(s: &str) -> bool {
    s.len() <= 4096 && !s.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
}

#[tauri::command]
pub async fn frugal_settings_set(app: AppHandle, key: String, value: String, folder: Option<String>) -> std::result::Result<(), String> {
    if !cli_word(&key) || !valid_setting_value(&value) {
        return Err(crate::i18n::t("error.invalid-request", &[]));
    }
    tauri::async_runtime::spawn_blocking(move || { (|| -> Result<()> {
        let folder = settings_folder(folder)?;
        let script = frugal_plugin_root(&app)?.join("hooks/settings.py");
        if !script.is_file() {
            return Err(crate::i18n::t("error.update-frugal-for-settings", &[]).into());
        }
        run(&mut settings_command(script, &["set", &key, &value], folder), Duration::from_secs(15))?;
        Ok(())
    })().map_err(|e| e.to_string().trim().to_string()) }).await.map_err(|e| e.to_string())?
}

// Old add commands opened an external terminal; reject those before registration.
fn current_frugal_script(app: &AppHandle) -> Result<PathBuf> {
    let script = frugal_script(app)?;
    let source = fs::read_to_string(&script)?;
    if !source.contains("login-command") || !source.contains("status") {
        return Err(crate::i18n::t("error.update-frugal-for-kind", &[]).into());
    }
    Ok(script)
}

#[tauri::command]
pub async fn accounts_order(app: AppHandle) -> std::result::Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || { (|| -> Result<Value> {
        let script = frugal_script(&app)?;
        if !fs::read_to_string(&script)?.contains("ranking") {
            return Err(crate::i18n::t("error.update-frugal-for-order", &[]).into());
        }
        let mut command = Command::new("python");
        command.arg("-u").arg(script).arg("ranking");
        let list: Value = serde_json::from_slice(&run(&mut command, Duration::from_secs(30))?)?;
        if !list.is_array() { return Err(crate::i18n::t("error.invalid-request", &[]).into()); }
        Ok(list)
    })().map_err(|e| e.to_string()) }).await.map_err(|e| e.to_string())?
}
#[tauri::command]
pub fn accounts_set_order(accounts: State<Mutex<Accounts>>, mode: String, ids: Value) -> std::result::Result<(), String> {
    let file = accounts.lock().unwrap().frugal_file();
    if set_frugal_order(&file, &mode, &ids).map_err(|e| e.to_string())? { Ok(()) } else { Err(crate::i18n::t("error.invalid-request", &[])) }
}

#[tauri::command]
pub async fn account_cli(app: AppHandle, args: Vec<String>, stdin: Option<String>) -> std::result::Result<Value, String> {
    let stored = app.state::<Mutex<Accounts>>().lock().unwrap().frugal_ids();
    if !valid_cli_args_with(&args, stdin.as_deref(), &stored) { return Err(crate::i18n::t("error.invalid-request", &[]).into()); }
    tauri::async_runtime::spawn_blocking(move || { (|| -> Result<Value> {
        let script = current_frugal_script(&app)?;
        let timeout = Duration::from_secs(if args[0] == "add" { 600 } else { 30 });
        if args[0] == "providers" {
            // The whole JSON list goes back to the renderer, not the last line.
            let mut command = Command::new("python");
            command.arg("-u").arg(script).arg("providers");
            let list: Value = serde_json::from_slice(&run(&mut command, timeout)?)?;
            if !list.is_array() { return Err(crate::i18n::t("error.update-frugal-for-kind", &[]).into()); }
            return Ok(json!({"code": 0, "providers": list}));
        }
        if args == ["training"] {
            // The training state goes back whole, like providers.
            let mut command = Command::new("python");
            command.arg("-u").arg(script).arg("training");
            let state: Value = serde_json::from_slice(&run(&mut command, timeout)?).unwrap_or(Value::Null);
            if !matches!(state["mode"].as_str(), Some("off" | "all" | "some")) || !state["allowed"].is_array() || !state["candidates"].is_array() {
                return Err(crate::i18n::t("error.update-frugal-for-training", &[]).into());
            }
            return Ok(json!({"code": 0, "training": state}));
        }
        let mut command = Command::new("python");
        // frugal opens no login window of its own: the account dialog signs in through a hidden terminal.
        command.arg("-u").arg(script).args(args).env("FRUGAL_DECK_LOGIN", "1");
        cli_lines(&app, &mut command, stdin, timeout)
    })().map_err(|e| e.to_string()) }).await.map_err(|e| e.to_string())?
}

// OpenRouter sign-in (OAuth PKCE): the browser goes to openrouter.ai, which sends the user back to a one-shot listener on this
// computer with a code; the code is exchanged for an API key that never leaves Rust until frugal reads it from stdin.
const OPENROUTER_AUTH: &str = "https://openrouter.ai/auth";
const OPENROUTER_KEYS: &str = "https://openrouter.ai/api/v1/auth/keys";
const OPENROUTER_DONE: &str = "<!doctype html><meta charset=\"utf-8\"><title>Frugal Deck</title><p>You can close this tab and return to Frugal Deck.</p>";
// The sign-in being waited on, so the renderer can cancel it.
static OPENROUTER_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn percent_encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn random_token() -> Result<String> {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

// S256 code challenge of a PKCE verifier.
fn pkce_challenge(verifier: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn openrouter_auth_url(callback: &str, challenge: &str, state: &str) -> String {
    format!("{OPENROUTER_AUTH}?callback_url={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&key_label={}",
        percent_encode(callback), percent_encode("Frugal Deck"))
}

// The code of `/callback?code=..&state=..`; None for any other path, a missing code or a state that is not ours.
fn callback_code(target: &str, state: &str) -> Option<String> {
    let url = tauri::Url::parse(&format!("http://localhost{target}")).ok()?;
    if url.path() != "/callback" { return None; }
    let pair = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
    if pair("state")? != state { return None; }
    pair("code").filter(|code| !code.is_empty())
}

// The target of a `GET <target> HTTP/1.1` request line.
fn request_target(head: &str) -> Option<&str> {
    head.lines().next()?.strip_prefix("GET ")?.split(' ').next()
}

// Answers one browser request; its code when it is the callback.
fn answer_callback(mut stream: TcpStream, state: &str) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while head.len() < 8192 && !head.windows(2).any(|w| w == b"\r\n") {
        match stream.read(&mut chunk) { Ok(0) | Err(_) => break, Ok(n) => head.extend_from_slice(&chunk[..n]) }
    }
    let code = request_target(&String::from_utf8_lossy(&head)).and_then(|target| callback_code(target, state));
    let (status, body) = if code.is_some() { ("200 OK", OPENROUTER_DONE) } else { ("404 Not Found", "") };
    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    code
}

// Waits for the callback until the timeout or a cancel (None).
fn wait_for_code(listener: &TcpListener, state: &str, cancel: &AtomicBool, timeout: Duration) -> Result<Option<String>> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) { return Ok(None); }
        if start.elapsed() >= timeout { return Err(crate::i18n::t("error.openrouter-sign-in-timeout", &[]).into()); }
        match listener.accept() {
            Ok((stream, _)) => if let Some(code) = answer_callback(stream, state) { return Ok(Some(code)); },
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.into()),
        }
    }
}

// No HTTP client is compiled in (see update.rs): Windows ships curl.exe, and the body goes through stdin.
fn openrouter_exchange(code: &str, verifier: &str) -> Result<String> {
    let mut command = Command::new(crate::elevated::system32().join("curl.exe"));
    command.args(["-sS", "--max-time", "30", "-A", "frugal-deck", "-X", "POST", "-H", "Content-Type: application/json", "--data-binary", "@-", OPENROUTER_KEYS]);
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let body = json!({"code": code, "code_verifier": verifier, "code_challenge_method": "S256"}).to_string();
    child.stdin.take().ok_or("no stdin")?.write_all(body.as_bytes())?;
    let output = child.wait_with_output()?;
    let reply: Value = if output.status.success() { serde_json::from_slice(&output.stdout).unwrap_or(Value::Null) } else { Value::Null };
    match reply["key"].as_str() {
        Some(key) if !key.is_empty() => Ok(key.to_owned()),
        _ => {
            let why = reply["error"]["message"].as_str().map(str::to_owned).unwrap_or_else(|| String::from_utf8_lossy(&output.stderr).trim().to_owned());
            Err(if why.is_empty() { crate::i18n::t("error.openrouter-no-key", &[]) } else { crate::i18n::t("error.openrouter-sign-in-failed", &[("error", &why)]) }.into())
        }
    }
}

// Signs in to OpenRouter in the browser and registers the key as the api account `id` on `model`, like `add api` with the key typed in.
#[tauri::command]
pub async fn account_openrouter_sign_in(app: AppHandle, id: String, model: String) -> std::result::Result<Value, String> {
    let stored = app.state::<Mutex<Accounts>>().lock().unwrap().frugal_ids();
    let args: Vec<String> = ["add", "api", &id, "openrouter", &model].map(str::to_owned).into();
    if !valid_cli_args_with(&args, Some("key\n"), &stored) { return Err(crate::i18n::t("error.invalid-request", &[])); }
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(previous) = OPENROUTER_CANCEL.lock().unwrap().replace(cancel.clone()) { previous.store(true, Ordering::Relaxed); }
    let flag = cancel.clone();
    let result = tauri::async_runtime::spawn_blocking(move || { (|| -> Result<Value> {
        let script = current_frugal_script(&app)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let (verifier, state) = (random_token()?, random_token()?);
        let callback = format!("http://localhost:{}/callback", listener.local_addr()?.port());
        app.opener().open_url(openrouter_auth_url(&callback, &pkce_challenge(&verifier), &state), None::<&str>)?;
        let cancelled = || crate::i18n::t("error.openrouter-sign-in-cancelled", &[]);
        let code = wait_for_code(&listener, &state, &flag, Duration::from_secs(300))?.ok_or_else(cancelled)?;
        drop(listener);
        let key = openrouter_exchange(&code, &verifier)?;
        if flag.load(Ordering::Relaxed) { return Err(cancelled().into()); }
        let key = format!("{key}\n");
        if !valid_key(Some(&key)) { return Err(crate::i18n::t("error.openrouter-no-key", &[]).into()); }
        let mut command = Command::new("python");
        // frugal opens no login window of its own: the account dialog signs in through a hidden terminal.
        command.arg("-u").arg(script).args(args).env("FRUGAL_DECK_LOGIN", "1");
        cli_lines(&app, &mut command, Some(key), Duration::from_secs(600))
    })().map_err(|e| e.to_string()) }).await.map_err(|e| e.to_string())?;
    let mut pending = OPENROUTER_CANCEL.lock().unwrap();
    if pending.as_ref().is_some_and(|current| Arc::ptr_eq(current, &cancel)) { *pending = None; }
    result
}

#[tauri::command]
pub fn account_openrouter_cancel() {
    if let Some(cancel) = OPENROUTER_CANCEL.lock().unwrap().as_ref() { cancel.store(true, Ordering::Relaxed); }
}

// A Claude session id, as frugal's `notice dismiss --session` accepts it.
fn valid_session(s: &str) -> bool { !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') }

// Frugal's login notices. `list` (for the chat `session`, if any) returns the rows, or an empty list when python, the plugin or its notice command is missing.
// `dismiss` hides one account everywhere, or only in `session`. Cheap: no model calls.
#[tauri::command]
pub async fn account_notices(app: AppHandle, action: String, id: Option<String>, session: Option<String>) -> std::result::Result<Value, String> {
    let stored = app.state::<Mutex<Accounts>>().lock().unwrap().frugal_ids();
    let invalid = || crate::i18n::t("error.invalid-request", &[]);
    if session.as_deref().is_some_and(|s| !valid_session(s)) { return Err(invalid()); }
    let dismiss = match (action.as_str(), &id) {
        ("list", None) => None,
        ("dismiss", Some(id)) if valid_id(id) || stored.contains(id) => Some(id.clone()),
        _ => return Err(invalid()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let script = frugal_script(&app).ok().filter(|script| fs::read_to_string(script).is_ok_and(|source| source.contains("notice dismiss")));
        let mut command = Command::new("python");
        match (&dismiss, &script) {
            (None, Some(script)) => { command.arg("-u").arg(script).args(["notice", "list", "--json"]); if let Some(s) = &session { command.env("CLAUDE_CODE_SESSION_ID", s); } }
            (None, None) => return Ok(json!([])),
            (Some(id), Some(script)) => {
                command.arg("-u").arg(script).args(["notice", "dismiss", id]);
                match &session { Some(s) => command.args(["--session", s]), None => command.arg("--all") };
            }
            (Some(_), None) => return Err(crate::i18n::t("error.install-frugal-first", &[])),
        }
        let out = match run(&mut command, Duration::from_secs(15)) { Ok(out) => out, Err(_) if dismiss.is_none() => return Ok(json!([])), Err(e) => return Err(e.to_string()) };
        if dismiss.is_some() { return Ok(Value::Null); }
        Ok(serde_json::from_slice::<Value>(&out).ok().filter(Value::is_array).unwrap_or_else(|| json!([])))
    }).await.map_err(|e| e.to_string())?
}

// Every model the installed OpenCode can reach, read off the thread that serves the UI. `refresh` re-reads models.dev first.
#[tauri::command]
pub async fn opencode_models(refresh: bool) -> std::result::Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || { (|| -> Result<Vec<String>> {
        let opencode = crate::chat::find_cli("opencode").ok_or_else(|| crate::i18n::t("error.opencode-missing", &[]))?;
        let mut command = Command::new(opencode);
        command.arg("models");
        if refresh { command.arg("--refresh"); }
        let models = parse_opencode_models(&String::from_utf8_lossy(&run(&mut command, Duration::from_secs(if refresh { 90 } else { 30 }))?));
        if models.is_empty() { return Err(crate::i18n::t("error.opencode-no-models", &[]).into()); }
        Ok(models)
    })().map_err(|e| e.to_string()) }).await.map_err(|e| e.to_string())?
}

// Saves an OpenCode account's models; the first stays in `model`, which the plugin runs.
#[tauri::command]
pub fn account_set_models(accounts: State<Mutex<Accounts>>, id: String, models: Vec<String>) -> std::result::Result<(), String> {
    let invalid = || crate::i18n::t("error.invalid-request", &[]);
    // The id is checked by finding it in accounts.json below.
    if models.is_empty() || models.len() > 500 || !models.iter().all(|m| valid_opencode_model(m)) { return Err(invalid()); }
    let mut unique: Vec<&String> = Vec::new();
    for model in &models { if !unique.contains(&model) { unique.push(model); } }
    let file = accounts.lock().unwrap().frugal_file();
    with_frugal_lock(&file, || {
        let mut data = read_strict(&file, Value::Null)?;
        let entry = data["accounts"].as_array_mut().and_then(|list| list.iter_mut().find(|e| e["id"] == id.as_str() && e["kind"] == "opencode"))
            .ok_or_else(invalid)?;
        entry["models"] = json!(unique);
        entry["model"] = json!(unique[0]);
        write_json(&file, &data)
    }).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn install_cli(app: AppHandle, kind: String) -> std::result::Result<Value, String> {
    if kind != "claude" { return Err(crate::i18n::t("error.invalid-request", &[]).into()); }
    tauri::async_runtime::spawn_blocking(move || { (|| -> Result<Value> {
        if crate::chat::find_claude().is_some() || crate::chat::find_cli("claude").is_some() {
            return Ok(json!({"code": 0, "last": "", "skipped": true}));
        }
        let npm = crate::chat::find_cli("npm").ok_or_else(|| crate::i18n::t("error.install-node-first", &[]))?;
        let mut command = Command::new(npm);
        command.args(["install", "-g", "@anthropic-ai/claude-code"]);
        cli_lines(&app, &mut command, None, Duration::from_secs(600))
    })().map_err(|e| e.to_string()) }).await.map_err(|e| e.to_string())?
}

pub fn publish(app: &AppHandle, accounts: &mut Accounts) -> Result<()> {
    accounts.apply_codex_caps();
    app.emit("accounts:changed", [accounts.snapshot(now())])?;
    Ok(())
}

#[tauri::command]
pub fn settings_mouse(accounts: State<Mutex<Accounts>>) -> bool { accounts.lock().unwrap().mouse() }
#[tauri::command]
pub fn settings_set_mouse(accounts: State<Mutex<Accounts>>, on: Value) -> std::result::Result<(), String> {
    let Some(on) = on.as_bool() else { return Ok(()); };
    accounts.lock().unwrap().set_mouse(on).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn settings_keep_transcripts(accounts: State<Mutex<Accounts>>) -> bool { accounts.lock().unwrap().keep_transcripts() }
#[tauri::command]
pub fn settings_set_keep_transcripts(accounts: State<Mutex<Accounts>>, on: Value) -> std::result::Result<(), String> {
    let Some(on) = on.as_bool() else { return Ok(()); };
    accounts.lock().unwrap().set_keep_transcripts(on).map_err(|e| e.to_string())
}
// A stored API key is printable text with no whitespace, as frugal reads it.
fn valid_api_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 4096 && !key.chars().any(|c| c.is_whitespace() || c.is_control())
}

// Higgsfield's credential is `id:secret`; Deck sends it later as `Authorization: Key id:secret`.
fn valid_higgsfield_key(key: &str) -> bool {
    valid_api_key(key) && key.split_once(':').is_some_and(|(id, secret)| !id.is_empty() && !secret.is_empty())
}

fn write_key_file(file: &Path, key: &str) -> Result<()> {
    fs::create_dir_all(file.parent().ok_or_else(|| crate::i18n::t("error.no-parent-folder", &[]))?)?;
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(".tmp");
    fs::write(&temporary, format!("{key}\n"))?;
    fs::rename(temporary, file)?;
    Ok(())
}

// Replaces the key of the api account `id` and nothing else, except frugal's logged-out mark that a 401 left, so the card reads Ready again. False when there is no such account.
fn replace_api_key(home: &Path, id: &str, key: &str) -> Result<bool> {
    let file = home.join(".frugal/accounts.json");
    let mut data = read_strict(&file, json!({}))?;
    let Some(entry) = data["accounts"].as_array_mut().and_then(|list| list.iter_mut().find(|e| e["id"] == id && e["kind"] == "api")) else { return Ok(false); };
    write_key_file(&home.join(".frugal").join(format!("api-{id}")).join("key"), key)?;
    if entry.as_object_mut().is_some_and(|o| o.remove("needs_login").is_some()) { write_json(&file, &data)?; }
    Ok(true)
}

// Higgsfield never joins frugal's accounts.json, which is its delegation list: its key lives in a Deck-only file.
fn higgsfield_file(home: &Path) -> PathBuf { home.join(".frugal-deck/higgsfield/key") }

// null without a key; otherwise the last four characters of its id, never the secret.
fn higgsfield_state(home: &Path) -> Value {
    let Ok(text) = fs::read_to_string(higgsfield_file(home)) else { return Value::Null; };
    let id = text.trim().split_once(':').map_or("", |(id, _)| id);
    json!({"tail": id.chars().skip(id.chars().count().saturating_sub(4)).collect::<String>()})
}

#[tauri::command]
pub fn account_set_key(app: AppHandle, accounts: State<Mutex<Accounts>>, id: String, key: String) -> std::result::Result<(), String> {
    let mut a = accounts.lock().unwrap();
    if !valid_id(&id) || !valid_api_key(&key) || !replace_api_key(&a.home, &id, &key).map_err(|e| e.to_string())? { return Err(crate::i18n::t("error.invalid-request", &[])); }
    publish(&app, &mut a).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn higgsfield_set_key(app: AppHandle, accounts: State<Mutex<Accounts>>, key: String) -> std::result::Result<(), String> {
    let mut a = accounts.lock().unwrap();
    if !valid_higgsfield_key(&key) { return Err(crate::i18n::t("error.invalid-request", &[])); }
    write_key_file(&higgsfield_file(&a.home), &key).map_err(|e| e.to_string())?;
    publish(&app, &mut a).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn higgsfield_delete_key(app: AppHandle, accounts: State<Mutex<Accounts>>) -> std::result::Result<(), String> {
    let mut a = accounts.lock().unwrap();
    match fs::remove_file(higgsfield_file(&a.home)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    publish(&app, &mut a).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn accounts_get(accounts: State<Mutex<Accounts>>) -> Value { accounts.lock().unwrap().snapshot(now()) }
#[tauri::command]
pub fn settings_roles(accounts: State<Mutex<Accounts>>) -> bool { accounts.lock().unwrap().roles() }
#[tauri::command]
pub fn settings_set_roles(app: AppHandle, accounts: State<Mutex<Accounts>>, on: Value) -> std::result::Result<(), String> {
    let Some(on) = on.as_bool() else { return Ok(()); };
    let mut a = accounts.lock().unwrap();
    a.set_roles(on).and_then(|()| publish(&app, &mut a)).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn accounts_rename(app: AppHandle, accounts: State<Mutex<Accounts>>, id: String, name: Value) -> std::result::Result<(), String> {
    let mut a = accounts.lock().unwrap();
    if a.rename_account(&id, &name).map_err(|e| e.to_string())? { publish(&app, &mut a).map_err(|e| e.to_string())?; }
    Ok(())
}
#[tauri::command]
pub fn accounts_set_cap(app: AppHandle, accounts: State<Mutex<Accounts>>, id: String, field: String, value: Value) -> std::result::Result<(), String> {
    let mut a = accounts.lock().unwrap();
    if a.set_account_cap(&id, &field, &value).map_err(|e| e.to_string())? { publish(&app, &mut a).map_err(|e| e.to_string())?; }
    Ok(())
}
#[tauri::command]
pub fn accounts_set_primary(app: AppHandle, accounts: State<Mutex<Accounts>>, id: String) -> std::result::Result<Value, String> {
    let mut a = accounts.lock().unwrap();
    if !a.claude_accounts().iter().any(|a| a["id"] == id) { return Ok(json!({"error": crate::i18n::t("error.invalid-request", &[])})); }
    a.set_primary(&id).and_then(|()| publish(&app, &mut a)).map_err(|e| e.to_string())?;
    read_now(&app, &id);
    Ok(json!({"ok": true}))
}

// main.js:404-408: the account a chat moves to shows its limits now instead of after its first turn; the main account has no -p reading.
pub fn read_now(app: &AppHandle, id: &str) {
    let Some(claude) = crate::chat::find_claude() else { return; };
    let (app, id) = (app.clone(), id.to_owned());
    thread::spawn(move || {
        let accounts = app.state::<Mutex<Accounts>>();
        if Accounts::refresh_readings(&accounts, &claude, &crate::chat::clean_env(), &HashSet::new(), Some(&id)).unwrap_or(false) {
            let _ = publish(&app, &mut accounts.lock().unwrap());
        }
    });
}

// Electron's `refreshing`: held by accounts:refresh, awaited by accounts:remove.
static REFRESHING: Mutex<()> = Mutex::new(());

#[tauri::command]
pub async fn accounts_refresh(app: AppHandle) {
    let _ = tauri::async_runtime::spawn_blocking(move || refresh(&app, false)).await;
}
fn refresh(app: &AppHandle, always_publish: bool) {
    let Some(claude) = crate::chat::find_claude() else { return; };
    let Ok(_running) = REFRESHING.try_lock() else { return; };
    let open = app.state::<crate::chat::Chats>().open_accounts();
    let accounts = app.state::<Mutex<Accounts>>();
    if Accounts::refresh_readings(&accounts, &claude, &crate::chat::clean_env(), &open, None).unwrap_or(false) || always_publish {
        let _ = publish(app, &mut accounts.lock().unwrap());
    }
}
// Caps are enforced only through exhausted_until, so capped delegates need fresh readings without the Usage screen open.
pub fn watch_caps(app: AppHandle) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(FRESH_MS as u64));
        if app.state::<Mutex<Accounts>>().lock().unwrap().has_caps() { refresh(&app, true); }
    });
}

fn find_account(accounts: &Mutex<Accounts>, id: &str) -> Option<Value> { accounts.lock().unwrap().claude_accounts().into_iter().find(|a| a["id"] == id) }

#[tauri::command]
pub async fn accounts_logout(app: AppHandle, id: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        let accounts = app.state::<Mutex<Accounts>>();
        let account = find_account(&accounts, &id);
        let claude = crate::chat::find_claude();
        let Some(account) = account else { return json!({"error": crate::i18n::t("error.invalid-request", &[])}); };
        let Some(claude) = claude else { return json!({"error": crate::chat::no_claude()}); };
        if app.state::<crate::chat::Chats>().open_accounts().contains(&id) { return json!({"error": crate::i18n::t("error.account-in-use", &[])}); }
        let mut command = Command::new(claude);
        {
            let a = accounts.lock().unwrap();
            command.args(["auth", "logout"]).env_clear().envs(crate::chat::account_env(&a, &account)).current_dir(&a.home);
        }
        let result = run(&mut command, Duration::from_secs(30)).map_or_else(|e| json!({"error": crate::i18n::t("error.sign-out-failed", &[("error", &e)])}), |_| json!({"ok": true}));
        let mut a = accounts.lock().unwrap();
        a.clear_emails();
        let _ = publish(&app, &mut a);
        result
    }).await.unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// A usage reading still running on this account would write sessions/ and projects/ back after the delete, so it is awaited first.
// The sign-in goes with the folder, so no claude auth logout is needed.
#[tauri::command]
pub async fn accounts_remove(app: AppHandle, id: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || {
        let accounts = app.state::<Mutex<Accounts>>();
        if id == MAIN || find_account(&accounts, &id).is_none() { return json!({"error": crate::i18n::t("error.invalid-request", &[])}); }
        if app.state::<crate::chat::Chats>().open_accounts().contains(&id) { return json!({"error": crate::i18n::t("error.account-in-use", &[])}); }
        drop(REFRESHING.lock());
        let mut a = accounts.lock().unwrap();
        let result = match a.remove_account(&id) {
            Ok(true) => json!({"ok": true}),
            Ok(false) => json!({"error": crate::i18n::t("error.invalid-request", &[])}),
            Err(e) => json!({"error": crate::i18n::t("error.delete-failed", &[("error", &e)])}),
        };
        let _ = publish(&app, &mut a);
        drop(a);
        crate::index::start(app.clone());
        result
    }).await.unwrap_or_else(|e| json!({"error": e.to_string()}))
}

pub(crate) fn mcp_scope(input: &Value) -> Option<Value> {
    if input["global"] == true { return Some(json!({"global": true})); }
    let folder = input["folder"].as_str()?;
    if !Path::new(folder).is_absolute() || !Path::new(folder).is_dir() { return None; }
    for kind in ["group", "workspace"] {
        if let Some(v) = input.get(kind) {
            if !v.as_str().is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 200) { return None; }
        }
    }
    Some(if truthy(&input["workspace"]) { json!({"folder": folder, "workspace": input["workspace"]}) }
        else if truthy(&input["group"]) { json!({"folder": folder, "group": input["group"]}) } else { json!({"folder": folder}) })
}
#[tauri::command]
pub fn mcp_set(app: AppHandle, accounts: State<Mutex<Accounts>>, scope: Value, names: Value, on: Option<Value>) -> std::result::Result<Value, String> {
    let Some(scope) = mcp_scope(&scope) else { return Ok(json!({"error": crate::i18n::t("error.invalid-folder", &[])})); };
    let on = on.unwrap_or_else(|| json!([]));
    let valid = |list: &Value| list.as_array().is_some_and(|a| a.len() <= 200 && a.iter().all(|n| n.as_str().is_some_and(|s| s.encode_utf16().count() <= 200)));
    if !valid(&names) || !valid(&on) {
        return Ok(json!({"error": crate::i18n::t("error.invalid-list", &[])}));
    }
    let mut a = accounts.lock().unwrap();
    if scope["global"] == true { return a.set_mcp_global(&on).map(|()| json!({"ok": true})).map_err(|e| e.to_string()); }
    a.set_mcp_off(&scope, &names).and_then(|()| a.set_mcp_on(&scope, &on)).and_then(|()| publish(&app, &mut a)).map_err(|e| e.to_string())?;
    Ok(json!({"ok": true}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn order_survives_mode_switch() {
        let file = std::env::temp_dir().join(format!("deck-order-{}.json", std::process::id()));
        fs::write(&file, r#"{"accounts":[{"id":"a"},{"id":"b"},{"id":"c"}],"order_mode":"custom","order":["c","a","b"]}"#).unwrap();
        let ids = |v: &[&str]| json!(v);
        let order = || read_strict(&file, Value::Null).unwrap()["order"].clone();
        assert!(set_frugal_order(&file, "recommended", &ids(&["c", "a", "b"])).unwrap());
        assert!(set_frugal_order(&file, "custom", &ids(&["a", "b", "c"])).unwrap());
        assert_eq!(order(), json!(["c", "a", "b"]));
        assert!(set_frugal_order(&file, "custom", &ids(&["b", "c", "a"])).unwrap());
        assert_eq!(order(), json!(["b", "c", "a"]));
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn settings_folder_is_an_existing_absolute_folder() {
        assert_eq!(settings_folder(None).unwrap(), None);
        let dir = std::env::temp_dir();
        assert_eq!(settings_folder(Some(dir.to_string_lossy().into_owned())).unwrap(), Some(dir.clone()));
        let missing = dir.join("deck-no-such-folder").to_string_lossy().into_owned();
        let bad = [String::new(), "relative\\folder".to_owned(), "..".to_owned(), format!("{}\nx", dir.display()), missing];
        for folder in bad {
            assert!(settings_folder(Some(folder.clone())).is_err(), "{folder:?}");
        }
    }

    #[test]
    fn valid_cli_gemini_gone() {
        let a = |tail: &[&str]| ["add", "gemini", "gg"].iter().chain(tail).map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!valid_cli_args(&a(&[]), Some("key\n")));
        assert!(!valid_cli_args(&a(&["--paid"]), Some("key\n")));
    }

    #[test]
    fn valid_cli_api_paid() {
        let a = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(valid_cli_args(&a(&["add", "api", "g", "google", "gemini-2.5-pro", "--paid"]), Some("AIza\n")));
        assert!(valid_cli_args(&a(&["add", "api", "g", "google", "gemini-2.5-pro", "--limit", "5", "month", "--paid"]), Some("AIza\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "g", "google", "gemini-2.5-pro", "--paid", "--limit", "5", "month"]), Some("AIza\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "g", "google", "gemini-2.5-pro", "--paid", "--paid"]), Some("AIza\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "o", "openai", "gpt-5", "--paid"]), Some("sk-x\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "g", "google", "--paid"]), Some("AIza\n")));
    }

    #[test]
    fn valid_cli_training() {
        let a = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(valid_cli_args(&a(&["training"]), None));
        assert!(valid_cli_args(&a(&["training", "off"]), None));
        assert!(valid_cli_args(&a(&["training", "all"]), None));
        assert!(valid_cli_args(&a(&["training", "some", "oc-free", "g2"]), None));
        assert!(!valid_cli_args(&a(&["training"]), Some("x\n")));
        assert!(!valid_cli_args(&a(&["training", "some"]), None));
        assert!(!valid_cli_args(&a(&["training", "on"]), None));
        assert!(!valid_cli_args(&a(&["training", "all", "x"]), None));
        assert!(!valid_cli_args(&a(&["training", "off", "x"]), None));
        assert!(!valid_cli_args(&a(&["training", "some", "--all"]), None));
        assert!(!valid_cli_args(&a(&["training", "some", "ok", "Bad Id"]), None));
        assert!(!valid_cli_args(&a(&["training", "some", "-x"]), None));
    }

    #[test]
    fn stored_ids_of_any_shape_can_be_removed() {
        let dir = std::env::temp_dir().join(format!("deck-dotted-{}", std::process::id()));
        fs::create_dir_all(dir.join(".frugal")).unwrap();
        fs::write(dir.join(".frugal/accounts.json"), r#"{"accounts":[{"id":"oc-glm-5.3-flash","kind":"opencode","model":"opencode/glm-5.3-flash-free"}]}"#).unwrap();
        let stored = Accounts::new(dir.clone(), dir.join(".codex")).frugal_ids();
        let _ = fs::remove_dir_all(&dir);
        let a = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let id = "oc-glm-5.3-flash";
        for args in [&["remove", id][..], &["status", id], &["login-command", id], &["limit", id, "off"], &["training", "some", id]] {
            assert!(!valid_cli_args(&a(args), None), "{args:?}");
            assert!(valid_cli_args_with(&a(args), None, &stored), "{args:?}");
        }
        assert!(!valid_cli_args_with(&a(&["remove", "oc-other.id"]), None, &stored));
        assert!(!valid_cli_args_with(&a(&["add", "grok", "new.id"]), None, &stored));
    }

    #[test]
    fn valid_cli_antigravity() {
        let a = |tail: &[&str]| ["add", "antigravity", "ag"].iter().chain(tail).map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(valid_cli_args(&a(&[]), None));
        assert!(valid_cli_args(&a(&["--paid"]), None));
        assert!(!valid_cli_args(&a(&[]), Some("key\n")));
        assert!(!valid_cli_args(&a(&["--paid", "--paid"]), None));
        assert!(!valid_cli_args(&a(&["--google"]), None));
        assert!(!valid_cli_args(&a(&["--other"]), None));
    }

    #[test]
    fn valid_cli_api() {
        let a = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(valid_cli_args(&a(&["add", "api", "k", "openai", "gpt-5"]), Some("sk-x\n")));
        assert!(valid_cli_args(&a(&["add", "api", "k", "openai", "gpt-5", "--limit", "10.5", "month"]), Some("sk-x\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "k", "openai", "gpt-5"]), None));
        assert!(!valid_cli_args(&a(&["add", "api", "k", "openai", "gpt-5", "--limit", "-1", "month"]), Some("sk-x\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "k", "openai", "gpt-5", "--limit", "1", "hour"]), Some("sk-x\n")));
        assert!(!valid_cli_args(&a(&["add", "api", "k", "--x", "gpt-5"]), Some("sk-x\n")));
        assert!(valid_cli_args(&a(&["providers"]), None));
        assert!(!valid_cli_args(&a(&["providers", "x"]), None));
        assert!(valid_cli_args(&a(&["limit", "k", "off"]), None));
        assert!(valid_cli_args(&a(&["limit", "k", "3.2", "week"]), None));
        assert!(!valid_cli_args(&a(&["limit", "k", "NaN", "week"]), None));
        assert!(!valid_cli_args(&a(&["limit", "k"]), None));
    }

    #[test]
    fn valid_cli_remove() {
        let a = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(valid_cli_args(&a(&["remove", "ag"]), None));
        assert!(!valid_cli_args(&a(&["remove", "ag"]), Some("key\n")));
        assert!(!valid_cli_args(&a(&["remove"]), None));
        assert!(!valid_cli_args(&a(&["remove", "ag", "x"]), None));
        assert!(!valid_cli_args(&a(&["remove", "../x"]), None));
    }

    pub(crate) struct TempDir(pub(crate) PathBuf);
    impl TempDir {
        pub(crate) fn new() -> Self {
            loop {
                let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
                let path = std::env::temp_dir().join(format!("deck-accounts-{}-{stamp}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{e}"),
                }
            }
        }
        fn accounts(&self) -> Accounts { Accounts::new(self.0.clone(), self.0.join(".codex")) }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let resolved = self.0.canonicalize().unwrap();
            assert_eq!(resolved.parent().unwrap(), std::env::temp_dir().canonicalize().unwrap());
            remove_tree(&resolved).unwrap();
        }
    }

    #[test]
    fn keep_transcripts_in_every_account() {
        let t = TempDir::new();
        let a = t.accounts();
        let main = t.0.join(".claude/settings.json");
        write_json(&main, &json!({"model": "opus", "cleanupPeriodDays": 7})).unwrap();
        let other = a.prepare_account(&json!("Side")).unwrap();
        fs::write(Path::new(string(&other["configDir"])).join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        assert!(a.finish_account(&other).unwrap());
        let side = Path::new(string(&other["configDir"])).join("settings.json");
        a.set_keep_transcripts(true).unwrap();
        assert_eq!(read_json(&main, Value::Null), json!({"model": "opus", "cleanupPeriodDays": KEEP_DAYS}));
        assert_eq!(read_json(&side, Value::Null), json!({"cleanupPeriodDays": KEEP_DAYS}));
        write_json(&side, &json!({"cleanupPeriodDays": 60})).unwrap();
        a.set_keep_transcripts(false).unwrap();
        assert_eq!(read_json(&main, Value::Null), json!({"model": "opus"}));
        assert_eq!(read_json(&side, Value::Null), json!({"cleanupPeriodDays": 60}));
        fs::write(&main, "{").unwrap();
        assert!(a.set_keep_transcripts(true).is_err());
        assert_eq!(read_json(&side, Value::Null), json!({"cleanupPeriodDays": KEEP_DAYS}));
    }

    // accounts.js:469-476: all 3 inline usage assertions.
    #[test]
    fn usage_and_year_rollover() {
        let at = local_stamp(2026, 10, 9, 12, 0) as f64 * 1000.0;
        let usage = parse_usage("Current session: 9% used · resets Nov 9, 3:10pm (America/Lima)\nCurrent week (all models): 95% used · resets Nov 9, 11pm (America/Lima)", at);
        assert_eq!(usage, json!({"fiveHour": {"pct": 9, "resetsAt": local_stamp(2026, 10, 9, 15, 10)}, "sevenDay": {"pct": 95, "resetsAt": local_stamp(2026, 10, 9, 23, 0)}}));
        assert_eq!(parse_usage("Current session: 0% used · resets Jan 2, 12am (X)", at)["fiveHour"]["resetsAt"], local_stamp(2027, 0, 2, 0, 0));
        assert_eq!(parse_usage("breakdown only", at), json!({"fiveHour": null, "sevenDay": null}));
    }

    // accounts.js:478-492: all 3 inline Codex assertions.
    #[test]
    fn codex_readings_skip_malformed_lines() {
        let dir = TempDir::new();
        let day = dir.0.join("sessions/2026/11/09");
        fs::create_dir_all(&day).unwrap();
        fs::write(day.join("rollout-a.jsonl"), [
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"other\"}}",
            "{\"type\":\"event_msg\",\"payload\":{\"rate_limits\":",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"limit_id\":\"codex\",\"primary\":{\"used_percent\":4.0,\"window_minutes\":300,\"resets_at\":1794255884},\"secondary\":{\"used_percent\":39.0,\"window_minutes\":10080,\"resets_at\":1794417951},\"credits\":{}}}}"
        ].join("\n")).unwrap();
        let limits = codex_limits(&dir.0);
        assert_eq!(limits["fiveHour"], json!({"pct": 4.0, "resetsAt": 1794255884}));
        assert_eq!(limits["sevenDay"], json!({"pct": 39.0, "resetsAt": 1794417951}));
        let empty = TempDir::new();
        assert_eq!(codex_limits(&empty.0), Value::Null);
    }

    // accounts.js:494-516,533-552: all 12 inline sharing, move and deletion assertions.
    #[test]
    fn sharing_moves_and_deletion_preserve_transcripts() {
        let dir = TempDir::new();
        let source = dir.0.join("a/projects/slug");
        fs::create_dir_all(&source).unwrap();
        let file = source.join("one.jsonl");
        fs::write(&file, "x").unwrap();
        let fresh = dir.0.join("b");
        share_transcript(&file, &fresh).unwrap();
        assert!(fs::symlink_metadata(fresh.join("projects/slug")).unwrap().is_symlink(), "missing folder becomes a junction");
        share_transcript(&file, &fresh).unwrap();
        let taken = dir.0.join("c");
        fs::create_dir_all(taken.join("projects/slug")).unwrap();
        fs::write(taken.join("projects/slug/own.jsonl"), "keep").unwrap();
        share_transcript(&file, &taken).unwrap();
        share_transcript(&file, &taken).unwrap();
        assert!(fs::symlink_metadata(taken.join("projects/slug")).unwrap().is_dir(), "real folder is kept");
        assert_eq!(fs::read_to_string(taken.join("projects/slug/own.jsonl")).unwrap(), "keep");
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"y").unwrap();
        assert_eq!(fs::read_to_string(taken.join("projects/slug/one.jsonl")).unwrap(), "xy", "hard link follows appends");
        share_transcript(&file, &dir.0.join("a")).unwrap();
        assert_eq!(names(&source), ["one.jsonl"], "own account is untouched");
        fs::create_dir_all(taken.join("projects/slug/one/subagents")).unwrap();
        fs::create_dir(source.join("one")).unwrap();
        fs::write(taken.join("projects/slug/one/subagents/agent.jsonl"), "sub").unwrap();
        fs::create_dir(taken.join("projects/other")).unwrap();
        fs::write(taken.join("projects/other/two.jsonl"), "two").unwrap();
        move_missing(&taken.join("projects"), &dir.0.join("a/projects")).unwrap();
        assert_eq!(fs::read_to_string(source.join("own.jsonl")).unwrap(), "keep", "own chat moves");
        assert_eq!(fs::read_to_string(source.join("one/subagents/agent.jsonl")).unwrap(), "sub", "folders merge");
        assert_eq!(fs::read_to_string(dir.0.join("a/projects/other/two.jsonl")).unwrap(), "two", "new project moves");
        move_missing(&fresh.join("projects"), &dir.0.join("a/projects")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "xy", "junction is skipped");
        fs::write(fresh.join("own.txt"), "x").unwrap();
        remove_tree(&fresh).unwrap();
        assert!(!fresh.exists(), "account folder is gone");
        assert_eq!(fs::read_to_string(&file).unwrap(), "xy", "junction target survives");
        remove_tree(&taken).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "xy", "hard-linked transcript survives");
    }

    fn unify_fixture(dir: &TempDir) -> (PathBuf, PathBuf) {
        let (main, side) = (dir.0.join(".claude"), dir.0.join(".claude-side"));
        fs::create_dir_all(main.join("projects/slug")).unwrap();
        fs::create_dir_all(side.join("projects/slug")).unwrap();
        (main, side)
    }

    #[test]
    fn unify_moves_drops_merges_backs_up_and_links() {
        let dir = TempDir::new();
        let (main, side) = unify_fixture(&dir);
        fs::write(main.join("projects/slug/shared.jsonl"), "x").unwrap();
        fs::hard_link(main.join("projects/slug/shared.jsonl"), side.join("projects/slug/shared.jsonl")).unwrap();
        fs::write(side.join("projects/slug/only.jsonl"), "mine").unwrap();
        fs::create_dir_all(side.join("projects/new/sub")).unwrap();
        fs::write(side.join("projects/new/sub/a.jsonl"), "a").unwrap();
        fs::write(main.join("projects/slug/same.jsonl"), "same").unwrap();
        fs::write(side.join("projects/slug/same.jsonl"), "same").unwrap();
        fs::write(main.join("projects/slug/MEMORY.md"), "- one\n- two").unwrap();
        fs::write(side.join("projects/slug/MEMORY.md"), "- two\n\n- three\n").unwrap();
        fs::write(main.join("projects/slug/diff.jsonl"), "main").unwrap();
        fs::write(side.join("projects/slug/diff.jsonl"), "side").unwrap();
        fs::create_dir_all(side.join("file-history/sid")).unwrap();
        fs::write(side.join("file-history/sid/v1"), "h").unwrap();
        unify_account_dirs(&side, &main).unwrap();
        assert_eq!(fs::read_to_string(main.join("projects/slug/only.jsonl")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(main.join("projects/new/sub/a.jsonl")).unwrap(), "a");
        assert_eq!(fs::read_to_string(main.join("projects/slug/shared.jsonl")).unwrap(), "x");
        assert_eq!(fs::read_to_string(main.join("projects/slug/MEMORY.md")).unwrap(), "- one\n- two\n- three\n");
        assert_eq!(fs::read_to_string(main.join("projects/slug/diff.jsonl")).unwrap(), "main");
        assert_eq!(fs::read_to_string(dir.0.join(".frugal-deck/backups/unify/.claude-side/projects/slug/diff.jsonl")).unwrap(), "side");
        assert_eq!(fs::read_to_string(main.join("file-history/sid/v1")).unwrap(), "h");
        for name in ["projects", "file-history"] {
            assert!(fs::symlink_metadata(side.join(name)).unwrap().is_symlink(), "{name} is a junction");
        }
        assert_eq!(fs::read_to_string(side.join("projects/slug/only.jsonl")).unwrap(), "mine", "reads through the junction");
        unify_account_dirs(&side, &main).unwrap();
        assert_eq!(fs::read_to_string(main.join("projects/slug/MEMORY.md")).unwrap(), "- one\n- two\n- three\n", "second run changes nothing");
        assert_eq!(fs::read_to_string(main.join("projects/slug/only.jsonl")).unwrap(), "mine");
    }

    #[test]
    fn unify_skips_an_account_with_a_live_session() {
        let dir = TempDir::new();
        let (main, side) = unify_fixture(&dir);
        fs::write(side.join("projects/slug/only.jsonl"), "mine").unwrap();
        fs::create_dir_all(side.join("sessions")).unwrap();
        fs::write(side.join("sessions/1.json"), json!({"pid": std::process::id()}).to_string()).unwrap();
        unify_account_dirs(&side, &main).unwrap();
        assert!(!fs::symlink_metadata(side.join("projects")).unwrap().is_symlink());
        assert!(side.join("projects/slug/only.jsonl").exists() && !main.join("projects/slug/only.jsonl").exists());
    }

    #[test]
    fn new_accounts_start_with_shared_folders() {
        let dir = TempDir::new();
        let account = dir.accounts().prepare_account(&json!("Fresh")).unwrap();
        let config = Path::new(string(&account["configDir"]));
        for name in ["projects", "file-history"] {
            assert!(fs::symlink_metadata(config.join(name)).unwrap().is_symlink(), "{name} is a junction");
            assert!(dir.0.join(".claude").join(name).is_dir());
        }
    }

    // accounts.js:518-531: all 6 inline pool and lock assertions.
    #[test]
    fn pool_preserves_fields_and_releases_lock_on_failure() {
        let dir = TempDir::new();
        let pool = dir.0.join("frugal/accounts.json");
        write_json(&pool, &json!({"opencode_allow_training": true, "accounts": [{"id": "old", "kind": "grok"}]})).unwrap();
        join_frugal_pool(&json!({"id": "new", "configDir": "c"}), &pool).unwrap();
        assert_eq!(read_strict(&pool, Value::Null).unwrap(), json!({"opencode_allow_training": true, "accounts": [{"id": "old", "kind": "grok"}, {"id": "new", "kind": "claude", "enabled": true, "used": 0, "day": "", "config_dir": "c"}]}));
        assert!(!dir.0.join("frugal/files.lock").exists(), "lock is released");
        fs::write(&pool, "{broken").unwrap();
        assert!(join_frugal_pool(&json!({"id": "x", "configDir": "c"}), &pool).is_err());
        assert_eq!(fs::read_to_string(&pool).unwrap(), "{broken", "unreadable pool is untouched");
        assert!(!dir.0.join("frugal/files.lock").exists(), "lock is released on failure");
        write_json(&pool, &json!({"accounts": [{"id": "new", "kind": "claude"}, {"id": "new", "kind": "grok"}]})).unwrap();
        leave_frugal_pool("new", &pool).unwrap();
        assert_eq!(read_strict(&pool, Value::Null).unwrap()["accounts"], json!([{"id": "new", "kind": "grok"}]), "only the Claude entry leaves");
    }

    #[test]
    fn order_validates_mode_and_drops_unknown_ids() {
        let dir = TempDir::new();
        let pool = dir.0.join("frugal/accounts.json");
        write_json(&pool, &json!({"keep": 1, "accounts": [{"id": "a"}, {"id": "b"}]})).unwrap();
        assert!(!set_frugal_order(&pool, "best", &json!(["a"])).unwrap());
        assert!(!set_frugal_order(&pool, "custom", &json!("a")).unwrap());
        assert!(set_frugal_order(&pool, "custom", &json!(["b", 3, "x", "a", "b"])).unwrap());
        assert_eq!(read_strict(&pool, Value::Null).unwrap(), json!({"keep": 1, "accounts": [{"id": "a"}, {"id": "b"}], "order_mode": "custom", "order": ["b", "a"]}));
        assert!(set_frugal_order(&pool, "recommended", &json!(["b", "a"])).unwrap());
        assert_eq!(read_strict(&pool, Value::Null).unwrap()["order"], json!(["b", "a"]), "recommended keeps the custom order");
        assert!(!dir.0.join("frugal/files.lock").exists());
    }

    // accounts.js:554: the inline account-dir assertion, with home injected into a temp dir.
    #[test]
    fn account_dirs_are_immediate_children_only() {
        let home = TempDir::new();
        let root = TempDir::new();
        let a = home.accounts();
        assert!(!a.is_account_dir(&json!(root.0.join(".claude-x"))) && !a.is_account_dir(&json!(home.0)) && a.is_account_dir(&json!(home.0.join(".claude-x"))));
        for dir in [json!(false), json!(home.0.join(".claude-")), json!(home.0.join("nested/.claude-x")), json!(home.0.join(".claude-x/../other"))] { assert!(!a.is_account_dir(&dir)); }
    }

    // accounts.js:50-78,199-214,292-310,351-365,410-425: supplemental lifecycle and snapshot coverage.
    #[test]
    fn lifecycle_preserves_settings_pool_and_main_transcripts() {
        let dir = TempDir::new();
        let mut a = dir.accounts();
        let account = a.prepare_account(&json!("  Work Account!  ")).unwrap();
        assert_eq!(account["id"], "work-account");
        assert!(!a.finish_account(&account).unwrap());
        fs::write(Path::new(string(&account["configDir"])).join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"","refreshToken":""}}"#).unwrap();
        assert!(!a.finish_account(&account).unwrap());
        let config = PathBuf::from(string(&account["configDir"]));
        fs::write(config.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        write_json(&config.join(".claude.json"), &json!({"keep": 1, "oauthAccount": {"emailAddress": "Work@Example.com"}})).unwrap();
        assert!(a.finish_account(&account).unwrap());
        assert_eq!(read_json(&config.join(".claude.json"), Value::Null)["keep"], 1);
        assert_eq!(read_json(&config.join(".claude.json"), Value::Null)["hasCompletedOnboarding"], true);
        assert!(a.prepare_account(&json!("Work Account!")).is_err());
        a.set_primary("work-account").unwrap();
        a.rename_account("work-account", &json!("  Renamed  ")).unwrap();
        a.save_reading("work-account", &json!({"fiveHour": {"pct": 10}}), 42.0).unwrap();
        a.set_account_cap("work-account", "fiveHour", &json!(53)).unwrap();
        a.set_roles(false).unwrap();
        let snapshot = a.snapshot(1000.0);
        assert_eq!(snapshot["primary"], "work-account");
        assert_eq!(snapshot["accounts"][1]["name"], "Renamed");
        assert_eq!(snapshot["accounts"][1]["email"], "Work@Example.com");
        assert!(!a.roles());
        fs::create_dir_all(config.join("projects/slug")).unwrap();
        fs::write(config.join("projects/slug/chat.jsonl"), "preserve").unwrap();
        assert!(!a.remove_account(MAIN).unwrap());
        assert!(a.remove_account("work-account").unwrap());
        assert_eq!(fs::read_to_string(dir.0.join(".claude/projects/slug/chat.jsonl")).unwrap(), "preserve");
        assert_eq!(a.claude_accounts().len(), 1);
        assert_eq!(a.primary()["id"], MAIN);
        assert!(!a.roles());
        for key in ["labels", "caps", "readings"] { assert!(a.load()[key].get("work-account").is_none()); }
        assert!(a.frugal_accounts().is_empty());
    }

    // accounts.js:235-289: supplemental caps, reset units, fallback and partial-reading coverage.
    #[test]
    fn caps_extend_only_and_partial_readings_merge() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let at = 1794250000000.0;
        let reading = json!({"fiveHour": {"pct": 50, "resetsAt": 1794255884}, "sevenDay": {"pct": 95, "resetsAt": "2026-11-11T17:25:51Z"}});
        assert_eq!(cap_exhausted_until(&reading, &json!({"fiveHour": 50, "sevenDay": 90}), &Value::Null, at), json!(1794417951.0));
        assert_eq!(cap_exhausted_until(&reading, &json!({"fiveHour": 50, "sevenDay": 90}), &json!(1794417951), at), Value::Null);
        assert_eq!(reset_unix(&json!(1794417951000_i64), at), 1794417951.0);
        assert_eq!(reset_unix(&json!("bad"), at), at / 1000.0 + 3600.0);
        assert_eq!(reset_unix(&Value::Null, at), at / 1000.0 + 3600.0);
        assert!(!a.save_reading("x", &json!({}), at).unwrap());
        assert!(a.save_reading("x", &reading, at).unwrap());
        a.save_reading("x", &json!({"fiveHour": {"pct": 1}}), at + 1.0).unwrap();
        assert_eq!(a.load()["readings"]["x"]["sevenDay"], reading["sevenDay"]);
        assert!(!a.set_account_cap(MAIN, "fiveHour", &json!(0)).unwrap());
        write_json(&a.frugal_file(), &json!({"accounts": [{"id": "x", "kind": "claude"}], "keep": true})).unwrap();
        assert!(!a.set_account_cap("x", "bad", &json!(0)).unwrap());
        assert!(!a.set_account_cap("x", "fiveHour", &json!("bad")).unwrap());
        for (input, expected) in [(json!("52.5"), 55.0), (json!(-1), 0.0), (json!(102), 100.0), (Value::Null, 0.0)] {
            assert!(a.set_account_cap("x", "fiveHour", &input).unwrap());
            assert_eq!(a.load()["caps"]["x"]["fiveHour"], json!(expected));
        }
        assert_eq!(read_json(&a.frugal_file(), Value::Null)["keep"], true);
    }

    #[test]
    fn caps_lift_only_their_own_mark() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let at = 1794250000000.0;
        write_json(&a.frugal_file(), &json!({"accounts": [{"id": "x", "kind": "claude"}, {"id": "y", "kind": "claude", "exhausted_until": 1794260000}]})).unwrap();
        for id in ["x", "y"] { assert!(a.set_account_cap(id, "fiveHour", &json!(75)).unwrap()); }
        let pool = || read_json(&a.frugal_file(), Value::Null)["accounts"].clone();
        a.save_reading("x", &json!({"fiveHour": {"pct": 80, "resetsAt": 1794255884}}), at).unwrap();
        assert_eq!((&pool()[0]["exhausted_until"], &pool()[0]["cap_until"]), (&json!(1794255884.0), &json!(1794255884.0)));
        for id in ["x", "y"] { a.save_reading(id, &json!({"fiveHour": {"pct": 3, "resetsAt": 1794273884}}), at + 1.0).unwrap(); }
        assert_eq!(pool(), json!([{"id": "x", "kind": "claude"}, {"id": "y", "kind": "claude", "exhausted_until": 1794260000}]));
    }

    // accounts.js:24-31,305-310,315-348,368-377: supplemental malformed-file safety.
    #[test]
    fn strict_writes_never_replace_unreadable_state() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let config = dir.0.join(".claude-x");
        fs::create_dir(&config).unwrap();
        fs::write(config.join(".claude.json"), "{broken").unwrap();
        assert!(ensure_onboarded(&config).is_err());
        assert_eq!(fs::read_to_string(config.join(".claude.json")).unwrap(), "{broken");
        fs::write(config.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        assert!(a.finish_account(&json!({"id": "x", "configDir": config})).is_err());
        assert!(!a.settings_file().exists());
        write_json(&a.frugal_file(), &json!({"accounts": []})).unwrap();
        fs::write(a.frugal_file(), "{broken").unwrap();
        assert!(leave_frugal_pool("x", &a.frugal_file()).is_err());
        assert_eq!(fs::read_to_string(a.frugal_file()).unwrap(), "{broken");
    }

    // accounts.js:80-99: supplemental MCP scopes, merge order and unrelated-setting preservation.
    #[test]
    fn mcp_scopes_merge_and_case_only_renames_preserve_settings() {
        let dir = TempDir::new();
        let a = dir.accounts();
        a.set_roles(false).unwrap();
        a.set_mcp_off(&json!({"group": "Old"}), &json!(["a", "b"])).unwrap();
        a.set_mcp_off(&json!({"group": "New"}), &json!(["b", "c"])).unwrap();
        a.rename_mcp_scope("group", "OLD", "New").unwrap();
        assert_eq!(a.mcp_off(&json!({"group": "new"})).unwrap(), json!(["b", "c", "a"]));
        assert_eq!(a.mcp_off(&json!({"group": "old"})).unwrap(), json!([]));
        a.rename_mcp_scope("group", "new", "NEW").unwrap();
        assert_eq!(a.mcp_off(&json!({"group": "new"})).unwrap(), json!(["b", "c", "a"]));
        a.set_mcp_off(&json!({"workspace": "Old", "group": "New"}), &json!(["w"])).unwrap();
        a.rename_mcp_scope("workspace", "Old", "Next").unwrap();
        assert_eq!(a.mcp_off(&json!({"workspace": "next"})).unwrap(), json!(["w"]));
        assert!(!a.roles());
        assert!(mcp_scope(&json!({"folder": dir.0, "group": null})).is_none());
        assert!(mcp_scope(&json!({"folder": dir.0})).is_some());
    }

    // accounts.js:38-70,102-114,199-219: supplemental discovery, snapshot and email-cache coverage.
    #[test]
    fn discovery_snapshot_and_email_cache_match_account_sources() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        let mut a = dir.accounts();
        let at = local_stamp(2026, 10, 9, 12, 0) as f64 * 1000.0;
        let work = dir.0.join(".claude-work");
        a.save(&json!({"primary": "unknown", "accounts": [
            {"id": "work", "name": "Work", "configDir": work},
            {"id": "alias", "configDir": work},
            {"id": "invalid/id", "configDir": dir.0.join(".claude-invalid")},
            {"id": "outside", "configDir": outside.0.join(".claude-outside")}
        ], "labels": {"work": "Label", "oc-api": "API"}})).unwrap();
        write_json(&a.frugal_file(), &json!({"accounts": [
            {"id": "work", "kind": "claude", "config_dir": work},
            {"id": "other", "kind": "claude", "config_dir": dir.0.join(".claude-other")},
            {"id": "off", "kind": "claude", "enabled": false, "config_dir": dir.0.join(".claude-off")},
            {"id": "oc-api", "kind": "grok", "model": "model", "used": 3, "day": local_day(at), "exhausted_until": at / 1000.0 + 60.0},
            {"id": "oc-codex", "kind": "codex", "used": 9, "day": "old", "needs_login": true},
            {"id": "disabled", "kind": "grok", "enabled": false}
        ]})).unwrap();
        assert_eq!(a.claude_accounts().iter().map(|v| string(&v["id"])).collect::<Vec<_>>(), ["main", "work", "other"]);
        assert_eq!(a.primary()["id"], MAIN);
        for config in [dir.0.join(".claude"), work.clone()] {
            fs::create_dir_all(&config).unwrap();
            fs::write(config.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        }
        write_json(&dir.0.join(".claude.json"), &json!({"oauthAccount": {"emailAddress": "same@example.com"}})).unwrap();
        write_json(&work.join(".claude.json"), &json!({"oauthAccount": {"emailAddress": "Same@Example.com"}})).unwrap();
        let snapshot = a.snapshot(at);
        assert_eq!(snapshot["accounts"][0]["sameLogin"], json!(["Label"]));
        assert_eq!(snapshot["accounts"][1]["sameLogin"], json!(["Main"]));
        assert_eq!(snapshot["accounts"][2]["email"], Value::Null);
        assert_eq!(snapshot["others"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["others"][0]["usedToday"], 3);
        assert_eq!(snapshot["others"][0]["capsApply"], "no-reading");
        assert_eq!(snapshot["others"][1]["usedToday"], 0);
        assert_eq!(snapshot["others"][1]["limits"], Value::Null);
        assert_eq!((&snapshot["others"][0]["signedIn"], &snapshot["others"][1]["signedIn"]), (&json!(true), &json!(false)));
        write_json(&work.join(".claude.json"), &json!({"oauthAccount": {"emailAddress": "new@example.com"}})).unwrap();
        assert_eq!(a.snapshot(at)["accounts"][1]["email"], "Same@Example.com");
        a.clear_emails();
        assert_eq!(a.snapshot(at)["accounts"][1]["email"], "new@example.com");
        fs::remove_file(work.join(".credentials.json")).unwrap();
        assert_eq!(a.snapshot(at)["accounts"][1]["email"], Value::Null);
        assert!(!a.rename_account("unknown", &json!("x")).unwrap());
        assert!(!a.rename_account("work", &json!(false)).unwrap());
        assert!(!a.rename_account("work", &json!("   ")).unwrap());
    }

    // accounts.js:139-190,264-265: supplemental Codex date order, last reading and cap enforcement.
    #[test]
    fn codex_uses_newest_day_and_last_rate_limit_and_applies_caps() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let older = a.codex_home.join("sessions/2026/10/31/rollout-old.jsonl");
        let newer = a.codex_home.join("sessions/2026/11/01/rollout-new.jsonl");
        for file in [&older, &newer] { fs::create_dir_all(file.parent().unwrap()).unwrap(); }
        fs::write(&older, "{\"rate_limits\":{\"primary\":{\"used_percent\":99,\"window_minutes\":300}}}").unwrap();
        fs::write(&newer, [
            json!({"rate_limits": {"primary": {"used_percent": 1, "window_minutes": 300}}}).to_string(),
            json!({"payload": {"rate_limits": {"primary": {"used_percent": "60", "window_minutes": 300, "resets_at": 1794255884}}}}).to_string(),
            "{\"rate_limits\":".into(),
            json!({"payload": {"rate_limits": null}}).to_string()
        ].join("\n")).unwrap();
        assert_eq!(codex_limits(&a.codex_home)["fiveHour"], json!({"pct": 60.0, "resetsAt": 1794255884}));
        write_json(&a.frugal_file(), &json!({"accounts": [{"id": "codex", "kind": "codex"}], "keep": 2})).unwrap();
        a.set_account_cap("codex", "fiveHour", &json!(50)).unwrap();
        a.apply_codex_caps();
        assert_eq!(read_json(&a.frugal_file(), Value::Null)["accounts"][0]["exhausted_until"], json!(1794255884.0));
        assert_eq!(read_json(&a.frugal_file(), Value::Null)["keep"], 2);
    }

    // accounts.js:442-459: supplemental execFile arguments/env/cwd, open/only/fresh filters and failure preservation.
    #[test]
    fn refresh_reads_only_stale_selected_accounts_and_preserves_failed_readings() {
        let dir = TempDir::new();
        let a = dir.accounts();
        for name in ["one", "two"] {
            let account = a.prepare_account(&json!(name)).unwrap();
            fs::write(Path::new(string(&account["configDir"])).join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
            a.finish_account(&account).unwrap();
        }
        let claude = dir.0.join("fake-claude.cmd");
        fs::write(&claude, "@echo off\r\nif not \"%~1\"==\"-p\" exit /b 9\r\nif not \"%~2\"==\"/usage\" exit /b 9\r\nif not \"%~3\"==\"--no-session-persistence\" exit /b 9\r\nif not \"%~4\"==\"--output-format\" exit /b 9\r\nif not \"%~5\"==\"json\" exit /b 9\r\necho %CD%>\"%CLAUDE_CONFIG_DIR%\\probe\"\r\necho {\"result\":\"Current session: 30%% used\"}\r\n").unwrap();
        let mut env = HashMap::from([("USERPROFILE".into(), dir.0.to_string_lossy().into_owned()), ("CODEX_HOME".into(), a.codex_home.to_string_lossy().into_owned())]);
        if let Ok(root) = std::env::var("SystemRoot") { env.insert("SystemRoot".into(), root); }
        let open = HashSet::from(["one".to_owned()]);
        let a = Mutex::new(a);
        let load = || a.lock().unwrap().load();
        assert!(Accounts::refresh_readings(&a, &claude, &env, &open, None).unwrap());
        assert_eq!(load()["readings"]["two"]["fiveHour"]["pct"], 30);
        assert!(load()["readings"]["one"].is_null());
        assert_eq!(fs::read_to_string(dir.0.join(".claude-two/probe")).unwrap().trim(), dir.0.to_string_lossy());
        assert!(Accounts::refresh_readings(&a, &claude, &env, &open, Some("one")).unwrap());
        assert_eq!(load()["readings"]["one"]["fiveHour"]["pct"], 30);
        assert!(!Accounts::refresh_readings(&a, &claude, &env, &open, Some("one")).unwrap());
        a.lock().unwrap().save_reading("one", &json!({"fiveHour": {"pct": 7}}), 1.0).unwrap();
        fs::write(&claude, "@exit /b 9\r\n").unwrap();
        assert!(Accounts::refresh_readings(&a, &claude, &env, &open, Some("one")).unwrap());
        assert_eq!(load()["readings"]["one"]["fiveHour"]["pct"], 7);
    }

    #[test]
    fn mcp_auto_and_delegate_only_are_exclusive() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let set = |changes: Value| a.set_mcp_access(changes.as_object().unwrap()).unwrap();
        set(json!({"air": {"auto": true}, "plugin:frugal:accounts": {"auto": true}}));
        assert_eq!(a.mcp_access().4, json!(["air"]));
        assert_eq!(a.mcp_access().3, json!([]));
        set(json!({"air": {"delegateOnly": true}}));
        assert_eq!(a.mcp_access().4, json!([]));
        assert_eq!(a.mcp_access().3, json!(["air"]));
        set(json!({"air": {"auto": true}}));
        set(json!({"air": {"accountsOff": []}}));
        assert_eq!(a.mcp_access().4, json!(["air"]));
        assert_eq!(a.mcp_access().3, json!([]));
        set(json!({"air": {"auto": true, "delegateOnly": true}}));
        assert_eq!(a.mcp_access().4, json!([]));
        assert_eq!(a.mcp_access().3, json!(["air"]));
        set(json!({"air": {"auto": false, "delegateOnly": false}}));
        assert_eq!(a.mcp_access().4, json!([]));
        assert_eq!(a.mcp_access().3, json!([]));
        a.set_mcp_global(&json!(["air"])).unwrap();
        a.add_deck_server("air", json!({"command": "air"})).unwrap();
        let before = a.chat_mcp(MAIN, &dir.0, None, &[], (&[], &[])).unwrap();
        set(json!({"air": {"auto": true}}));
        assert_eq!(a.chat_mcp(MAIN, &dir.0, None, &[], (&[], &[])).unwrap(), before);
    }

    #[test]
    fn chat_mcp_loads_active_store_servers_for_every_account() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let side = a.prepare_account(&json!("Side")).unwrap();
        fs::write(Path::new(string(&side["configDir"])).join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        assert!(a.finish_account(&side).unwrap());
        let side_id = string(&side["id"]);
        a.set_primary(side_id).unwrap();
        assert_eq!(a.primary()["id"], side_id);
        let folder = dir.0.join("Project");
        let native = json!({"type": "http", "url": "https://example.com/mcp"});
        let stored = json!({"command": "deck-mcp", "args": ["argument with spaces"]});
        write_json(&a.claude_json(&a.main_account()), &json!({
            "mcpServers": {"main-only": native, "own": native, "own-local": native}
        })).unwrap();
        write_json(&a.claude_json(&side), &json!({
            "mcpServers": {"own": native}, "projects": {"elsewhere": {"mcpServers": {"own-local": native}}}
        })).unwrap();
        let names = ["deck", "off", "own", "own-local", "plugin:frugal:accounts"];
        a.set_mcp_global(&json!(names.iter().copied().chain(["main-only"]).collect::<Vec<_>>())).unwrap();
        a.set_mcp_off(&json!({"folder": folder}), &json!(["off"])).unwrap();
        assert!(a.chat_mcp(side_id, &folder, None, &[], (&[], &[])).unwrap().2.is_none());
        for name in names { a.add_deck_server(name, stored.clone()).unwrap(); }
        let file = dir.0.join(".frugal-deck/store/.claude.json");
        assert_eq!(read_strict(&file, Value::Null).unwrap()["mcpServers"], a.deck_servers());
        assert_eq!(a.load()["mcpServers"], Value::Null);
        for id in [side_id, MAIN] {
            let (allowed, denied, config, _) = a.chat_mcp(id, &folder, None, &[], (&[], &[])).unwrap();
            assert!(allowed.contains(&json!({"serverCommand": ["deck-mcp", "argument with spaces"]})));
            assert!(denied.contains(&json!({"serverName": "off"})));
            assert_eq!(config.unwrap()["mcpServers"], json!({"deck": stored}));
        }
        a.remove_deck_server("deck").unwrap();
        assert!(read_strict(&file, Value::Null).unwrap()["mcpServers"].get("deck").is_none());
    }

    #[test]
    fn migrate_deck_servers_preserves_store_and_settings() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let old = json!({"command": "old"});
        let new = json!({"command": "new"});
        a.save(&json!({"primary": "side", "mcpServers": {"legacy": old, "current": old}})).unwrap();
        a.add_deck_server("current", new.clone()).unwrap();
        a.migrate_deck_servers().unwrap();
        assert_eq!(a.deck_servers(), json!({"current": new, "legacy": old}));
        assert_eq!(a.load(), json!({"primary": "side"}));
        a.remove_deck_server("legacy").unwrap();
        a.migrate_deck_servers().unwrap();
        assert_eq!(a.deck_servers(), json!({"current": new}));
    }

    #[test]
    fn chat_mcp_auto_picked_unpicked_and_failure() {
        let dir = TempDir::new();
        let a = dir.accounts();
        a.add_deck_server("air", json!({"type": "stdio", "command": "air"})).unwrap();
        a.add_deck_server("other", json!({"url": "https://example.com/mcp"})).unwrap();
        a.learn_mcp_targets(json!({"linear": [{"serverUrl": "https://mcp.linear.app/mcp"}], "plugin:frugal:accounts": [{"serverCommand": ["python", "server.py"]}]}).as_object().unwrap().clone()).unwrap();
        a.set_mcp_global(&json!(["other", "linear"])).unwrap();
        a.set_mcp_off(&json!({"folder": dir.0}), &json!(["air"])).unwrap();
        a.set_mcp_access(json!({"air": {"auto": true}, "other": {"auto": true}, "linear": {"auto": true}}).as_object().unwrap()).unwrap();
        let picked = vec!["air".into()];
        let unpicked = vec!["other".into(), "linear".into(), "plugin:frugal:accounts".into()];
        let (allowed, denied, config, delegates) = a.chat_mcp(MAIN, &dir.0, None, &[], (&picked, &unpicked)).unwrap();
        assert!(allowed.contains(&json!({"serverCommand": ["air"]})));
        assert!(allowed.contains(&json!({"serverCommand": ["python", "server.py"]})));
        assert!(!denied.contains(&json!({"serverName": "air"})));
        assert!(denied.contains(&json!({"serverUrl": "https://example.com/mcp"})));
        assert!(denied.contains(&json!({"serverUrl": "https://mcp.linear.app/mcp"})));
        assert_eq!(config.unwrap()["mcpServers"], json!({"air": {"type": "stdio", "command": "air"}}));
        assert_eq!(delegates, ["other", "linear"]);
        assert!(a.deck_servers()["other"].is_object());
        a.set_mcp_access(json!({"air": {"accountsOff": ["sm"]}}).as_object().unwrap()).unwrap();
        let (allowed, denied, config, _) = a.chat_mcp("sm", &dir.0, None, &[], (&picked, &unpicked)).unwrap();
        assert!(!allowed.contains(&json!({"serverCommand": ["air"]})));
        assert!(denied.contains(&json!({"serverName": "air"})));
        assert!(config.is_none());
        // On failure every Auto MCP server is unpicked; global and scoped checks never load it.
        let (allowed, denied, config, delegates) = a.chat_mcp(MAIN, &dir.0, None, &[], (&[], &["air".into(), "other".into(), "linear".into()])).unwrap();
        assert_eq!(allowed, [json!({"serverCommand": ["python", "server.py"]})]);
        assert!(denied.contains(&json!({"serverName": "air"})));
        assert!(config.is_none());
        assert_eq!(delegates, ["air", "other", "linear"]);
    }

    #[test]
    fn chat_mcp_delegate_only() {
        let dir = TempDir::new();
        let a = dir.accounts();
        a.add_deck_server("air", json!({"type": "stdio", "command": "npx", "args": ["-y", "air"]})).unwrap();
        a.learn_mcp_targets(json!({"linear": [{"serverUrl": "https://mcp.linear.app/mcp"}], "plugin:frugal:accounts": [{"serverCommand": ["python", "server.py"]}]}).as_object().unwrap().clone()).unwrap();
        a.set_mcp_global(&json!(["air"])).unwrap();
        a.set_mcp_on(&json!({"folder": dir.0}), &json!(["linear"])).unwrap();
        assert_eq!(a.mcp_access().3, json!([]));
        let changes = json!({"air": {"delegateOnly": true}, "linear": {"delegateOnly": true}, "plugin:frugal:accounts": {"delegateOnly": true}});
        a.set_mcp_access(changes.as_object().unwrap()).unwrap();
        a.set_mcp_access(changes.as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().3, json!(["air", "linear"]));
        let (allowed, denied, config, delegate_only) = a.chat_mcp("main", &dir.0, None, &[], (&[], &[])).unwrap();
        assert_eq!(allowed, [json!({"serverCommand": ["python", "server.py"]})]);
        assert_eq!(denied, [json!({"serverName": "air"}), json!({"serverCommand": ["npx", "-y", "air"]}), json!({"serverName": "linear"}), json!({"serverUrl": "https://mcp.linear.app/mcp"})]);
        assert!(config.is_none());
        assert_eq!(delegate_only, [json!("air"), json!("linear")]);
        a.set_mcp_access(json!({"air": {"accountsOff": []}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().3, json!(["air", "linear"]));
        a.set_mcp_access(json!({"air": {"delegateOnly": false}, "linear": {"delegateOnly": false}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().3, json!([]));
        let (allowed, denied, config, delegate_only) = a.chat_mcp("main", &dir.0, None, &[], (&[], &[])).unwrap();
        assert!(allowed.contains(&json!({"serverCommand": ["npx", "-y", "air"]})));
        assert!(allowed.contains(&json!({"serverUrl": "https://mcp.linear.app/mcp"})));
        assert!(denied.is_empty() && delegate_only.is_empty());
        assert!(config.unwrap()["mcpServers"]["air"].is_object());
    }

    #[test]
    fn chat_mcp_merges_global_and_scopes_once() {
        let dir = TempDir::new();
        let a = dir.accounts();
        let folder = dir.0.join("work");
        a.set_mcp_off(&json!({"folder": folder}), &json!(["a", "b"])).unwrap();
        a.set_mcp_off(&json!({"group": "Topic"}), &json!(["b", "c"])).unwrap();
        a.set_mcp_off(&json!({"workspace": "Space"}), &json!(["d", "a"])).unwrap();
        a.set_mcp_off(&json!({"workspace": "Other"}), &json!(["e"])).unwrap();
        let names = |list: Vec<Value>| list.iter().map(|v| v["serverName"].clone()).collect::<Vec<_>>();
        assert_eq!(names(a.chat_mcp("main", &folder, Some("topic"), &["SPACE".into()], (&[], &[])).unwrap().1), ["a", "b", "c", "d"]);
        assert_eq!(names(a.chat_mcp("main", &folder, None, &[], (&[], &[])).unwrap().1), ["a", "b"]);
        assert_eq!(a.chat_mcp("main", &dir.0, None, &[], (&[], &[])).unwrap(), (vec![], vec![], None, vec![]));
        a.add_deck_server("notion", json!({"type": "http", "url": "https://mcp.notion.com/mcp"})).unwrap();
        a.add_deck_server("air", json!({"type": "stdio", "command": "npx", "args": ["-y", "air"]})).unwrap();
        a.set_mcp_on(&json!({"group": "Topic"}), &json!(["notion", "gone"])).unwrap();
        a.set_mcp_global(&json!(["air", "linear", "a"])).unwrap();
        let mut learned = serde_json::Map::new();
        learned.insert("linear".into(), json!([{"serverUrl": "https://mcp.linear.app/mcp"}]));
        learned.insert("plugin:frugal:accounts".into(), json!([{"serverCommand": ["python", "server.py"]}]));
        a.learn_mcp_targets(learned).unwrap();
        a.set_mcp_off(&json!({"workspace": "Other"}), &json!(["plugin:frugal:accounts"])).unwrap();
        let (allowed, denied, config, _) = a.chat_mcp("main", &folder, Some("TOPIC"), &["other".into()], (&[], &[])).unwrap();
        assert_eq!(allowed, [json!({"serverCommand": ["npx", "-y", "air"]}), json!({"serverUrl": "https://mcp.linear.app/mcp"}),
            json!({"serverUrl": "https://mcp.notion.com/mcp"}), json!({"serverName": "gone"}), json!({"serverCommand": ["python", "server.py"]})]);
        assert_eq!(names(denied), ["a", "b", "c"]);
        assert_eq!(config.unwrap()["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["air", "notion"]);
        assert_eq!(a.chat_mcp("main", &dir.0, None, &[], (&[], &[])).unwrap().2.unwrap()["mcpServers"].as_object().unwrap().len(), 1);
        a.set_mcp_access(json!({"air": {"accountsOff": ["sm"]}, "plugin:frugal:accounts": {"accountsOff": ["sm"]}}).as_object().unwrap()).unwrap();
        let (allowed, denied, config, _) = a.chat_mcp("sm", &dir.0, None, &[], (&[], &[])).unwrap();
        assert_eq!(allowed, [json!({"serverUrl": "https://mcp.linear.app/mcp"}), json!({"serverName": "a"}), json!({"serverCommand": ["python", "server.py"]})]);
        assert_eq!(denied, [json!({"serverName": "air"}), json!({"serverCommand": ["npx", "-y", "air"]}), json!({"serverName": "notion"})]);
        assert!(config.is_none());
        a.set_mcp_access(json!({"air": {"accountsOff": [], "delegates": false}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().1, json!(["air"]));
        assert_eq!(a.mcp_access().2, json!({}));
        a.set_mcp_access(json!({"air": {"accountsOff": [], "kinds": ["claude", "codex"]}, "other": {"accountsOff": [], "kinds": ["grok"]}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().1, json!([]));
        assert_eq!(a.mcp_access().2, json!({"air": ["claude", "codex"], "other": ["grok"]}));
        a.set_mcp_access(json!({"air": {"accountsOff": [], "kinds": []}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().1, json!(["air"]));
        assert_eq!(a.mcp_access().2, json!({"other": ["grok"]}));
        a.set_mcp_access(json!({"air": {"accountsOff": [], "kinds": ["codex"]}}).as_object().unwrap()).unwrap();
        a.set_mcp_access(json!({"air": {"accountsOff": [], "kinds": ["claude", "codex", "grok", "opencode"]}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().1, json!([]));
        assert_eq!(a.mcp_access().2, json!({"other": ["grok"]}));
        a.set_mcp_access(json!({"air": {"accountsOff": [], "delegates": false}}).as_object().unwrap()).unwrap();
        a.set_mcp_access(json!({"air": {"accountsOff": [], "kinds": ["opencode", "grok", "codex", "claude"]}}).as_object().unwrap()).unwrap();
        assert_eq!(a.mcp_access().1, json!([]));
        assert_eq!(a.mcp_access().2, json!({"other": ["grok"]}));
        assert_eq!(a.chat_mcp("sm", &dir.0, None, &[], (&[], &[])).unwrap().2.unwrap()["mcpServers"].as_object().unwrap().len(), 1);
        let mut learned = serde_json::Map::new();
        learned.insert("claude.ai Notion".into(), json!([{"serverUrl": "https://mcp.notion.com/mcp"}]));
        a.learn_mcp_targets(learned).unwrap();
        a.set_mcp_global(&json!(["air", "linear", "a", "claude.ai Notion"])).unwrap();
        let (allowed, denied, _, _) = a.chat_mcp("main", &folder, Some("TOPIC"), &[], (&[], &[])).unwrap();
        assert!(allowed.contains(&json!({"serverUrl": "https://mcp.notion.com/mcp"})));
        assert!(denied.contains(&json!({"serverName": "claude.ai Notion"})) && !denied.contains(&json!({"serverUrl": "https://mcp.notion.com/mcp"})));
        assert!(!a.chat_mcp("main", &dir.0, None, &[], (&[], &[])).unwrap().1.contains(&json!({"serverName": "claude.ai Notion"})));
        a.rename_mcp_scope("group", "Topic", "Next").unwrap();
        assert_eq!(a.mcp_on(&json!({"group": "next"})).unwrap(), json!(["notion", "gone"]));
    }

    #[test]
    fn opencode_models_output_is_parsed_and_stored_per_account() {
        let output = "opencode/big-pickle
openai/gpt-5.4

  anthropic/claude-sonnet-4  
not a model
openai/gpt-5.4
-x/flag
noslash
openrouter/meta/llama:free
";
        assert_eq!(parse_opencode_models(output), ["opencode/big-pickle", "openai/gpt-5.4", "anthropic/claude-sonnet-4", "openrouter/meta/llama:free"]);
        assert!(parse_opencode_models("

").is_empty());
        assert_eq!(account_models(&json!({"models": ["a/b", 3, "c/d"], "model": "a/b"})), [json!("a/b"), json!("c/d")]);
        assert_eq!(account_models(&json!({"model": "a/b"})), [json!("a/b")], "an account from before the list keeps its one model");
        assert!(account_models(&json!({"kind": "opencode"})).is_empty());
    }

    #[test]
    fn openrouter_sign_in_helpers() {
        // RFC 7636 appendix B.
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(random_token().unwrap().len(), 43);
        assert_ne!(random_token().unwrap(), random_token().unwrap());
        assert_eq!(percent_encode("http://localhost:5/callback a"), "http%3A%2F%2Flocalhost%3A5%2Fcallback%20a");
        let url = openrouter_auth_url("http://localhost:5/callback", "abc", "st");
        assert_eq!(url, "https://openrouter.ai/auth?callback_url=http%3A%2F%2Flocalhost%3A5%2Fcallback&code_challenge=abc&code_challenge_method=S256&state=st&key_label=Frugal%20Deck");
        assert_eq!(request_target("GET /callback?code=a HTTP/1.1\r\nHost: x\r\n\r\n"), Some("/callback?code=a"));
        assert_eq!(request_target("POST /callback HTTP/1.1\r\n"), None);
        assert_eq!(callback_code("/callback?code=a%2Bb&state=st", "st"), Some("a+b".into()));
        assert_eq!(callback_code("/callback?state=st&code=c", "st"), Some("c".into()));
        assert_eq!(callback_code("/callback?code=c&state=other", "st"), None, "a state that is not ours");
        assert_eq!(callback_code("/callback?code=c", "st"), None);
        assert_eq!(callback_code("/callback?code=&state=st", "st"), None);
        assert_eq!(callback_code("/favicon.ico", "st"), None);
        assert_eq!(callback_code("/other?code=c&state=st", "st"), None);
    }

    #[test]
    fn openrouter_callback_is_answered_and_cancelled() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let visit = move |target: &'static str| thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(stream, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        });
        let answer = |target: &'static str| {
            let client = visit(target);
            let code = answer_callback(listener.accept().unwrap().0, "st");
            (code, client.join().unwrap())
        };
        let (code, reply) = answer("/favicon.ico");
        assert!(code.is_none() && reply.starts_with("HTTP/1.1 404"));
        let (code, reply) = answer("/callback?code=c&state=bad");
        assert!(code.is_none() && reply.starts_with("HTTP/1.1 404"));
        let (code, reply) = answer("/callback?code=c&state=st");
        assert_eq!(code, Some("c".into()));
        assert!(reply.contains("You can close this tab and return to Frugal Deck."));
        let cancel = AtomicBool::new(true);
        assert_eq!(wait_for_code(&listener, "st", &cancel, Duration::from_secs(10)).unwrap(), None);
    }

    #[test]
    fn api_keys_are_non_empty_without_whitespace() {
        assert!(valid_api_key("sk-abc_123"));
        for bad in ["", " ", "sk abc", "sk-abc\n", "\tsk", "sk\u{a0}abc", "sk\0abc"] { assert!(!valid_api_key(bad), "{bad:?}"); }
        assert!(!valid_api_key(&"k".repeat(4097)));
    }

    #[test]
    fn higgsfield_keys_are_id_colon_secret() {
        assert!(valid_higgsfield_key("e5d1:s3cr3t") && valid_higgsfield_key("id:se:cret"));
        for bad in ["", "e5d1", ":secret", "id:", ":", "id: secret", "id:sec ret", "id:secret\n"] { assert!(!valid_higgsfield_key(bad), "{bad:?}"); }
    }

    #[test]
    fn changing_a_key_replaces_only_the_key() {
        let temp = TempDir::new();
        let accounts = temp.accounts();
        let stored = json!({"accounts": [
            {"id": "ds", "kind": "api", "provider": "deepseek", "model": "m", "needs_login": true, "spend_limit": 5.0, "spend": {"usd": 1.5}},
            {"id": "oc", "kind": "opencode", "model": "opencode/big-pickle"}
        ]});
        write_json(&accounts.frugal_file(), &stored).unwrap();
        let key = temp.0.join(".frugal/api-ds/key");
        assert!(replace_api_key(&temp.0, "ds", "sk-new").unwrap());
        assert_eq!(fs::read_to_string(&key).unwrap(), "sk-new\n");
        let mut expected = stored.clone();
        expected["accounts"][0].as_object_mut().unwrap().remove("needs_login");
        assert_eq!(read_json(&accounts.frugal_file(), json!({})), expected, "the 401 mark clears and nothing else in frugal's file changes");
        assert!(!replace_api_key(&temp.0, "oc", "sk-new").unwrap() && !replace_api_key(&temp.0, "nope", "sk-new").unwrap(), "only an api account has a key to change");
        assert!(!temp.0.join(".frugal/api-oc").exists());
    }

    #[test]
    fn higgsfield_stays_out_of_frugals_account_list() {
        let temp = TempDir::new();
        let mut accounts = temp.accounts();
        assert_eq!(accounts.snapshot(0.0)["higgsfield"], Value::Null);
        write_key_file(&higgsfield_file(&temp.0), "e5d1:s3cr3t").unwrap();
        let snapshot = accounts.snapshot(0.0);
        assert_eq!(snapshot["higgsfield"], json!({"tail": "e5d1"}), "the card shows the id's tail, never the secret");
        assert!(snapshot["others"].as_array().unwrap().is_empty(), "no delegate entry");
        assert!(!accounts.frugal_file().exists(), "frugal's accounts.json is not created or touched");
    }

    #[test]
    fn openrouter_and_deepseek_keys_list_as_their_own_kinds() {
        let temp = TempDir::new();
        let mut accounts = temp.accounts();
        let stored = json!({
            "order_mode": "custom",
            "order": ["deepseek", "gem", "openrouter", "oc"],
            "accounts": [
                {"id": "openrouter", "kind": "api", "provider": "openrouter", "model": "openrouter/deepseek/deepseek-v4.1-flash", "data_dir": "d1", "spend_limit": 5.0, "spend_period": "week"},
                {"id": "gem", "kind": "api", "provider": "google", "model": "google/gemini-3.8-flash", "data_dir": "d2"},
                {"id": "deepseek", "kind": "api", "provider": "deepseek", "model": "deepseek/deepseek-v4-flash", "data_dir": "d3"},
                {"id": "oc", "kind": "opencode", "model": "opencode/big-pickle"},
                {"id": "old", "kind": "api"}
            ]
        });
        write_json(&accounts.frugal_file(), &stored).unwrap();
        let before = fs::read(accounts.frugal_file()).unwrap();
        let others = accounts.snapshot(0.0)["others"].clone();
        let kinds: Vec<(&str, &str)> = others.as_array().unwrap().iter().map(|a| (a["id"].as_str().unwrap(), a["kind"].as_str().unwrap())).collect();
        assert_eq!(kinds, [("openrouter", "openrouter"), ("gem", "api"), ("deepseek", "deepseek"), ("oc", "opencode"), ("old", "api")], "only OpenRouter and DeepSeek keys change kind; other keys stay api");
        assert_eq!((&others[0]["provider"], &others[0]["spendLimit"], &others[0]["spendPeriod"]), (&json!("openrouter"), &json!(5.0), &json!("week")));
        assert_eq!((&others[0]["signedIn"], &others[2]["signedIn"]), (&json!(true), &json!(true)), "a key account is signed in, as before");
        assert_eq!(fs::read(accounts.frugal_file()).unwrap(), before, "frugal's file, with the keys' accounts, their order and the other accounts, is not rewritten");
        assert_eq!(read_json(&accounts.frugal_file(), json!({})), stored);
        assert_eq!(listed_kind(&json!({"kind": "api", "provider": "openrouter"})), "openrouter");
        assert_eq!(listed_kind(&json!({"kind": "opencode", "provider": "openrouter"})), "opencode", "only an api account takes its provider's kind");
        assert_eq!(listed_kind(&json!({})), "");
    }

    #[test]
    fn plans_read_from_the_sign_in() {
        assert_eq!(plan_name("max", "default_claude_max_20x"), json!("Max 20x"));
        assert_eq!(plan_name("max", "default_claude_max_5x"), json!("Max 5x"));
        assert_eq!(plan_name("pro", "default_claude_ai"), json!("Pro"));
        assert_eq!(plan_name("", "default_claude_max_5x"), Value::Null);
        let dir = std::env::temp_dir().join(format!("deck-plan-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!((claude_plan(&dir), codex_plan(&dir)), (Value::Null, Value::Null));
        fs::write(dir.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"","subscriptionType":"team","rateLimitTier":"default_raven"}}"#).unwrap();
        assert_eq!(claude_plan(&dir), json!("Team"));
        use base64::Engine;
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}"#);
        fs::write(dir.join("auth.json"), format!(r#"{{"tokens":{{"id_token":"e30.{claims}.sig"}}}}"#)).unwrap();
        assert_eq!(codex_plan(&dir), json!("Plus"));
        fs::write(dir.join("auth.json"), r#"{"OPENAI_API_KEY":"k","tokens":null}"#).unwrap();
        assert_eq!(codex_plan(&dir), Value::Null);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn grok_plan_reads_settings_cache() {
        let temp = TempDir::new();
        let mut accounts = temp.accounts();
        let home = temp.0.join("grok-profile");
        let cache = home.join("settings_cache.json");
        write_json(&accounts.frugal_file(), &json!({"accounts": [{"id": "grok", "kind": "grok", "home": home}]})).unwrap();
        assert_eq!(grok_plan(&home), Value::Null);

        write_json(&cache, &json!({"payload": r#"{"settings":{"subscription_tier_display":"Free","subscription_tier":"free"}}"#})).unwrap();
        assert_eq!(grok_plan(&home), json!("Free"));
        assert_eq!(accounts.snapshot(0.0)["others"][0]["plan"], json!("Free"));

        write_json(&cache, &json!({"payload": r#"{"settings":{"subscription_tier_display":"SuperGrok"}}"#})).unwrap();
        assert_eq!(accounts.snapshot(0.0)["others"][0]["plan"], json!("SuperGrok"));

        write_json(&cache, &json!({"payload": r#"{"settings":{"subscription_tier":"supergrok"}}"#})).unwrap();
        assert_eq!(grok_plan(&home), json!("supergrok"));
        write_json(&cache, &json!({"payload": "invalid JSON"})).unwrap();
        assert_eq!(grok_plan(&home), Value::Null);
    }

    #[test]
    fn shared_plans_reach_antigravity_and_api_accounts() {
        let temp = TempDir::new();
        let mut accounts = temp.accounts();
        let file = temp.0.join(".frugal/plans.json");
        write_json(&accounts.frugal_file(), &json!({"accounts": [{"id": "gem", "kind": "api"}, {"id": "agy", "kind": "antigravity"}]})).unwrap();
        assert_eq!(shared_plans(&temp.0), json!({}));
        assert_eq!(accounts.snapshot(0.0)["others"][0]["plan"], Value::Null);

        write_json(&file, &json!({"gem": {"tier": "free", "label": "Free tier", "source": "google-429", "checked": 1}, "agy": {"tier": "paid", "label": "Paid"}})).unwrap();
        let plans = shared_plans(&temp.0);
        assert_eq!((&plans["gem"]["label"], &plans["gem"]["tier"], &plans["gem"]["source"]), (&json!("Free tier"), &json!("free"), &json!("google-429")));
        let others = accounts.snapshot(0.0)["others"].clone();
        assert_eq!((&others[0]["plan"], &others[0]["planSource"], &others[1]["plan"]), (&json!("Free tier"), &json!("google-429"), &json!("Paid")));

        fs::write(&file, "{broken").unwrap();
        assert_eq!(shared_plans(&temp.0), json!({}));
        assert_eq!(accounts.snapshot(0.0)["others"][0]["plan"], Value::Null);
    }
}
