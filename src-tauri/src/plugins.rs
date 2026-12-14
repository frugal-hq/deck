use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};
use crate::accounts::{array, is_frugal, object, read_json, read_strict, run, string, Accounts};
use crate::chat::{claude_env, find_claude, no_claude};
use crate::suggest::{self, Entry};

type Result<T> = std::result::Result<T, String>;
const FRUGAL: &str = "frugal@frugal";

fn expired_orphan(marker: &str, now: u128) -> bool {
    marker.trim().parse::<u64>().is_ok_and(|at| now.saturating_sub(u128::from(at)) > 24 * 60 * 60 * 1000)
}

pub fn clean_orphaned_versions(store: &Path) {
    let plugins_dir = store.join("plugins");
    let Ok(registry) = read_strict(&plugins_dir.join("installed_plugins.json"), Value::Null) else { return };
    let Some(plugins) = registry["plugins"].as_object() else { return };
    let path_key = |path: &Path| path.components().collect::<PathBuf>().to_string_lossy().to_lowercase();
    let mut installed = BTreeSet::new();
    for entries in plugins.values() {
        let Some(entries) = entries.as_array() else { return };
        for entry in entries {
            let Some(path) = entry["installPath"].as_str().filter(|path| !path.is_empty()) else { return };
            let path = store.join(path);
            installed.insert(path_key(&path));
            if let Ok(real) = path.canonicalize() { installed.insert(path_key(&real)); }
        }
    }
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else { return };
    let now = now.as_millis();
    let cache = plugins_dir.join("cache");
    if !cache.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.is_symlink()) { return; }
    let Ok(root) = cache.canonicalize() else { return };
    let dirs = |path| fs::read_dir(path).into_iter().flatten().flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir() && !kind.is_symlink()))
        .map(|entry| entry.path());
    for version in dirs(cache).flat_map(dirs).flat_map(dirs) {
        let Ok(real) = version.canonicalize() else { continue };
        if !real.strip_prefix(&root).is_ok_and(|relative| relative.components().count() == 3)
            || installed.contains(&path_key(&version)) || installed.contains(&path_key(&real)) { continue; }
        let marker = real.join(".orphaned_at");
        match fs::read_to_string(&marker) {
            Ok(marker) if expired_orphan(&marker, now) => {
                if let Err(error) = fs::remove_dir_all(&real) {
                    crate::activity::log("plugin", &format!("Could not delete orphaned plugin version {}: {error}", version.display()));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if let Err(error) = fs::File::create_new(&marker).and_then(|mut file| write!(file, "{now}")) {
                    if error.kind() != ErrorKind::AlreadyExists {
                        crate::activity::log("plugin", &format!("Could not mark orphaned plugin version {}: {error}", version.display()));
                    }
                }
            }
            _ => {}
        }
    }
}

fn filter_states(states: &Value) -> Value {
    json!(states.as_object().into_iter().flatten().filter(|(id, state)| id.as_str() != FRUGAL && matches!(state.as_str(), Some("off" | "auto"))).map(|(id, state)| (id.clone(), state.clone())).collect::<serde_json::Map<_, _>>())
}

pub fn enabled_plugins(states: &Value, picked: Option<&[String]>) -> Value {
    json!(filter_states(states).as_object().unwrap().iter().map(|(id, state)| (id.clone(), json!(*state == "auto" && picked.is_none_or(|picked| picked.contains(id))))).collect::<serde_json::Map<_, _>>())
}

// A plugin an account enables in its own settings.json is the Deck's call too: it loads only if the store enables it.
pub fn chat_enabled_plugins(states: &Value, picked: Option<&[String]>, store_settings: &Value, account_settings: &Value) -> Value {
    let mut enabled = enabled_plugins(states, picked);
    let map = enabled.as_object_mut().unwrap();
    for id in account_settings["enabledPlugins"].as_object().into_iter().flat_map(|plugins| plugins.keys()) {
        if id != FRUGAL && !map.contains_key(id) { map.insert(id.clone(), json!(store_settings["enabledPlugins"][id] == true)); }
    }
    enabled
}

pub fn shared_plugin_dirs(installed: &Value, store_settings: &Value, states: &Value, picked: Option<&[String]>) -> Vec<PathBuf> {
    let enabled = enabled_plugins(states, picked);
    let mut dirs = Vec::new();
    for (id, entries) in installed["plugins"].as_object().into_iter().flatten() {
        if id == FRUGAL || enabled.get(id).unwrap_or(&store_settings["enabledPlugins"][id]) != true { continue; }
        if let Some(dir) = array(entries).iter().filter_map(|entry| entry["installPath"].as_str().map(PathBuf::from)).find(|dir| dir.is_dir()) {
            if !dirs.contains(&dir) { dirs.push(dir); }
        }
    }
    dirs
}

fn auto_candidates(settings: &Value) -> Vec<String> {
    let mut candidates: Vec<_> = array(&settings["mcpAuto"]).iter().filter_map(Value::as_str).filter(|name| !is_frugal(name)).map(str::to_owned)
        .chain(filter_states(&settings["pluginStates"]).as_object().unwrap().iter().filter(|(_, state)| *state == "auto").map(|(id, _)| id.clone())).collect();
    candidates.sort();
    candidates.dedup();
    candidates
}

fn validate_picked(reply: Value, candidates: &[String]) -> Result<Vec<String>> {
    if reply.as_object().is_none_or(|fields| fields.len() != 1) { return Err(crate::i18n::t("error.invalid-auto-picks", &[]).into()); }
    let picked = reply["picked"].as_array().ok_or_else(|| crate::i18n::t("error.invalid-auto-picks", &[]))?;
    picked.iter().map(|name| name.as_str().filter(|name| candidates.iter().any(|candidate| candidate == name)).map(str::to_owned).ok_or_else(|| crate::i18n::t("error.invalid-auto-picks", &[]).into())).collect()
}

// The picker is injected so cache, resume and failure paths never need a live Claude process in tests.
fn auto_pick(entry: &Value, candidates: &[String], prompt: Option<&str>, resume: bool, pick: impl FnOnce() -> Result<Value>) -> Result<(Vec<String>, bool)> {
    if prompt.is_none() && entry["candidates"] == json!(candidates) {
        if let Ok(picked) = validate_picked(json!({ "picked": entry["picked"] }), candidates) { return Ok((picked, false)); }
    }
    if resume { return Err(crate::i18n::t("error.no-cached-auto-picks", &[]).into()); }
    Ok((validate_picked(pick()?, candidates)?, true))
}

pub fn auto_picks(app: &AppHandle, folder: &Path, group: Option<&str>, workspace: Option<&str>, prompt: Option<&str>, resume: bool) -> Option<Vec<String>> {
    let state = app.state::<Mutex<Accounts>>();
    let settings = state.lock().unwrap().load();
    let candidates = auto_candidates(&settings);
    if candidates.is_empty() { return None; }
    let key = format!("{}|{}", folder.to_string_lossy().to_lowercase(), group.unwrap_or_default());
    let result = auto_pick(&settings["autoPicks"][&key], &candidates, prompt, resume, || {
        let claude = match std::fs::File::open(folder.join("CLAUDE.md")) {
            Ok(file) => BufReader::new(file).lines().take(60).collect::<std::io::Result<Vec<_>>>().map_err(|e| e.to_string())?.join("\n"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.to_string()),
        };
        // The folder's stack from its files, plus the words of its CLAUDE.md, the group, the workspace and the first prompt; no model runs.
        let entries = auto_entries(&state.lock().unwrap(), &candidates);
        let mut signals = suggest::detect_stack(folder);
        for text in [claude.as_str(), group.unwrap_or_default(), workspace.unwrap_or_default(), prompt.unwrap_or_default()] { signals.extend(suggest::terms(text)); }
        let picked: Vec<_> = suggest::rank(&entries, &signals, 3).into_iter().take(5).map(|hit| hit.id).collect();
        Ok(json!({ "picked": picked }))
    });
    match result {
        Ok((picked, fresh)) => {
            if fresh {
                let accounts = state.lock().unwrap();
                let mut settings = accounts.load();
                object(object(&mut settings).entry("autoPicks").or_insert_with(|| json!({}))).insert(key, json!({ "candidates": candidates, "picked": picked }));
                if let Err(error) = accounts.save(&settings) { crate::debug_log!("chat", "Failed to save Auto picks: {error}"); }
            }
            Some(picked)
        }
        Err(error) => { crate::debug_log!("chat", "Auto picks failed: {error}"); None }
    }
}

#[tauri::command]
pub fn auto_picks_clear(accounts: State<'_, Mutex<Accounts>>) -> Result<()> {
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    object(&mut settings).remove("autoPicks");
    accounts.save(&settings).map_err(|e| e.to_string())
}

fn list(accounts: &Accounts) -> Value {
    let dir = accounts.store_dir();
    let installed = read_json(&dir.join("plugins/installed_plugins.json"), json!({}));
    let settings = read_json(&dir.join("settings.json"), json!({}));
    let describe = |id: &str, entries: &Value| {
        let description = array(entries).iter().find_map(|entry| {
            let path = entry["installPath"].as_str()?;
            read_json(&Path::new(path).join(".claude-plugin/plugin.json"), json!({}))["description"].as_str().map(str::to_owned)
        }).unwrap_or_default();
        let version = array(entries).iter().find_map(|entry| entry["version"].as_str()).unwrap_or_default();
        json!({ "id": id, "description": description, "version": version, "enabled": settings["enabledPlugins"][id] == true })
    };
    let plugins: Vec<_> = installed["plugins"].as_object().into_iter().flatten().filter(|(id, _)| id.as_str() != FRUGAL).map(|(id, entries)| describe(id, entries)).collect();
    // Frugal is listed apart: it is always on and has no state to set.
    let frugal = installed["plugins"].get(FRUGAL).map(|entries| describe(FRUGAL, entries));
    json!({ "plugins": plugins, "frugal": frugal, "states": filter_states(&accounts.load()["pluginStates"]) })
}

#[tauri::command]
pub fn plugins_list(accounts: State<'_, Mutex<Accounts>>) -> Value { list(&accounts.lock().unwrap()) }

#[tauri::command]
pub fn plugins_set(accounts: State<'_, Mutex<Accounts>>, states: Value) -> Result<()> {
    if !states.is_object() { return Err(crate::i18n::t("error.invalid-request", &[]).into()); }
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    object(&mut settings).insert("pluginStates".into(), filter_states(&states));
    accounts.save(&settings).map_err(|e| e.to_string())
}

// A workspace or group can turn a plugin on or off against the global states: pluginsOn and pluginsOff hold the ids, keyed like the MCP scopes.
fn scope_key(scope: &Value) -> Result<String> {
    ["workspace", "group"].into_iter().find_map(|kind| {
        let name = scope[kind].as_str().filter(|name| !name.is_empty() && name.encode_utf16().count() <= 200)?;
        Some(format!("{kind}:{}", name.to_lowercase()))
    }).ok_or_else(|| crate::i18n::t("error.invalid-scope", &[]).into())
}

#[tauri::command]
pub fn plugins_scope_list(accounts: State<'_, Mutex<Accounts>>, scope: Value) -> Result<Value> {
    let key = scope_key(&scope)?;
    let settings = accounts.lock().unwrap().load();
    let ids = |field: &str| if settings[field][key.as_str()].is_array() { settings[field][key.as_str()].clone() } else { json!([]) };
    Ok(json!({ "on": ids("pluginsOn"), "off": ids("pluginsOff") }))
}

#[tauri::command]
pub fn plugins_scope_set(accounts: State<'_, Mutex<Accounts>>, scope: Value, off: Value, on: Value) -> Result<()> {
    let key = scope_key(&scope)?;
    let valid = |ids: &Value| ids.as_array().is_some_and(|ids| ids.len() <= 200 && ids.iter().all(|id| id.as_str().is_some_and(|id| id != FRUGAL && valid_id(id))));
    if !valid(&off) || !valid(&on) { return Err(crate::i18n::t("error.invalid-list", &[]).into()); }
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    for (field, ids) in [("pluginsOff", &off), ("pluginsOn", &on)] {
        let map = object(object(&mut settings).entry(field).or_insert_with(|| json!({})));
        if array(ids).is_empty() { map.remove(&key); } else { map.insert(key.clone(), ids.clone()); }
    }
    accounts.save(&settings).map_err(|e| e.to_string())
}

// The global states with the chat's workspaces and group applied: an on-list clears a plugin's state, an off-list sets it off, and off wins.
pub fn scoped_states(settings: &Value, topic: Option<&str>, workspaces: &[String]) -> Value {
    let mut states = filter_states(&settings["pluginStates"]);
    let keys: Vec<String> = workspaces.iter().map(|name| format!("workspace:{}", name.to_lowercase())).chain(topic.map(|name| format!("group:{}", name.to_lowercase()))).collect();
    let ids = |field: &str| keys.iter().flat_map(|key| array(&settings[field][key.as_str()]).iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>()).collect::<Vec<_>>();
    let map = states.as_object_mut().unwrap();
    for id in ids("pluginsOn") { map.remove(&id); }
    for id in ids("pluginsOff") { map.insert(id, json!("off")); }
    states
}

pub fn valid_id(id: &str) -> bool {
    let parts: Vec<_> = id.split('@').collect();
    parts.len() == 2 && parts.iter().all(|part| !part.is_empty() && part.len() <= 200 && part.starts_with(|c: char| c.is_ascii_alphanumeric()) && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
}

// Every plugin of the installed marketplaces, with the tags, keywords and category its entry carries.
fn catalog_entries(accounts: &Accounts) -> Result<Vec<Entry>> {
    let dir = accounts.store_dir().join("plugins/marketplaces");
    let mut catalog = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(catalog),
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() { continue; }
        let marketplace = read_strict(&entry.path().join(".claude-plugin/marketplace.json"), json!({})).map_err(|e| e.to_string())?;
        let name = string(&marketplace["name"]);
        for plugin in array(&marketplace["plugins"]) {
            let id = format!("{}@{name}", string(&plugin["name"]));
            if id == FRUGAL || !valid_id(&id) { continue; }
            let tags = ["tags", "keywords"].iter().flat_map(|key| array(&plugin[*key])).filter_map(Value::as_str).chain(plugin["category"].as_str()).map(str::to_owned).collect();
            catalog.push(Entry { id, name: string(&plugin["name"]).to_owned(), tags, description: string(&plugin["description"]).to_owned() });
        }
    }
    Ok(catalog)
}

fn catalog_json(entries: &[Entry]) -> Value {
    json!(entries.iter().map(|entry| (entry.id.clone(), json!(entry.description))).collect::<serde_json::Map<_, _>>())
}

fn catalog(accounts: &Accounts) -> Result<Value> { Ok(catalog_json(&catalog_entries(accounts)?)) }

// The Auto candidates as catalog entries: a plugin keeps its tags and description, an MCP server brings the names of its tools.
fn auto_entries(accounts: &Accounts, candidates: &[String]) -> Vec<Entry> {
    let known = catalog_entries(accounts).unwrap_or_default();
    let tools = read_json(&accounts.home.join(".frugal/mcp-tools.json"), json!({}));
    candidates.iter().map(|id| {
        let found = known.iter().find(|entry| entry.id == *id);
        let tool_names: Vec<_> = array(&tools[id.as_str()]).iter().filter_map(|tool| tool["name"].as_str()).collect();
        Entry {
            id: id.clone(),
            name: id.split('@').next().unwrap_or(id).to_owned(),
            tags: found.map(|entry| entry.tags.clone()).unwrap_or_default(),
            description: format!("{} {}", found.map_or("", |entry| entry.description.as_str()), tool_names.join(" ")),
        }
    }).collect()
}

fn command(accounts: &Accounts, env: HashMap<String, String>) -> Result<Command> {
    let mut command = Command::new(find_claude().ok_or_else(no_claude)?);
    command.env_clear().envs(env).current_dir(&accounts.home).stdin(Stdio::null());
    Ok(command)
}

fn validate_find(reply: Value, catalog: &Value) -> Result<Value> {
    let fields = reply.as_object().ok_or_else(|| crate::i18n::t("error.invalid-plugin-suggestion", &[]))?;
    if fields.len() == 1 && reply["none"].as_str().is_some_and(|s| !s.trim().is_empty()) { return Ok(reply); }
    let id = reply["id"].as_str().ok_or_else(|| crate::i18n::t("error.invalid-plugin-suggestion", &[]))?;
    if fields.len() != 2 || id == FRUGAL || !valid_id(id) || catalog.get(id).is_none() || !reply["why"].as_str().is_some_and(|s| !s.trim().is_empty()) { return Err(crate::i18n::t("error.invalid-plugin-suggestion", &[]).into()); }
    Ok(reply)
}

#[tauri::command]
pub async fn plugin_find(app: AppHandle, request: String) -> Result<Value> {
    if request.trim().is_empty() || request.encode_utf16().count() > 2000 { return Err(crate::i18n::t("error.invalid-request", &[]).into()); }
    tauri::async_runtime::spawn_blocking(move || {
        let entries = catalog_entries(&app.state::<Mutex<Accounts>>().lock().unwrap())?;
        find_reply(&entries, &request)
    }).await.map_err(|e| e.to_string())?
}

fn why(hit: &suggest::Hit) -> String { crate::i18n::t("suggest.why", &[("terms", &hit.terms.join(", "))]) }

// Keyword match over names, tags and descriptions, no model: up to 5 plugins, best first; the first one is the suggestion.
fn find_reply(entries: &[Entry], request: &str) -> Result<Value> {
    let results: Vec<Value> = suggest::rank(entries, &suggest::terms(request), 1).iter().take(5).map(|hit| json!({ "id": hit.id, "why": why(hit) })).collect();
    let Some(best) = results.first() else { return Ok(json!({ "none": crate::i18n::t("plugins.find.none", &[]) })) };
    validate_find(json!({ "id": best["id"], "why": best["why"] }), &catalog_json(entries))?;
    Ok(json!({ "id": best["id"], "why": best["why"], "results": results }))
}

#[tauri::command]
pub async fn plugin_install(app: AppHandle, id: String) -> Result<String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut command = {
            let state = app.state::<Mutex<Accounts>>();
            let accounts = state.lock().unwrap();
            if id == FRUGAL || !valid_id(&id) || catalog(&accounts)?.get(&id).is_none() { return Err(crate::i18n::t("error.unknown-plugin", &[]).into()); }
            command(&accounts, claude_env(&accounts, Some(&accounts.store_dir())))?
        };
        command.args(["plugin", "install", &id]);
        let output = run(&mut command, Duration::from_secs(60)).map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&output).lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default().trim().to_owned())
    }).await.map_err(|e| e.to_string())?
}

// An import copies the version the account had; this pulls each marketplace and updates the plugin in the store.
// frugal stays out: the Deck updates it itself.
#[tauri::command]
pub async fn plugins_update(app: AppHandle, names: Vec<String>) -> Result<Vec<String>> {
    refresh_plugins(app, names, false).await
}

pub(crate) async fn refresh_plugins(app: AppHandle, names: Vec<String>, reinstall: bool) -> Result<Vec<String>> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = app.state::<Mutex<Accounts>>().lock().unwrap().store_dir();
        crate::activity::check_plugins(&store);
        let mut errors = Vec::new();
        let mut markets = HashMap::new();
        let run_step = |args: &[&str]| {
            let state = app.state::<Mutex<Accounts>>();
            let accounts = state.lock().unwrap();
            command(&accounts, claude_env(&accounts, Some(&store))).and_then(|mut command| {
                drop(accounts);
                run(command.args(args), Duration::from_secs(120)).map_err(|e| format!("{}: {e}", args.join(" ")))
            })
        };
        for (index, name) in names.iter().enumerate() {
            let Some((_, market)) = name.rsplit_once('@').filter(|_| valid_id(name) && (reinstall || name != FRUGAL)) else { continue };
            let event = if reinstall { "config:plugin-progress" } else { "consolidate:progress" };
            let _ = app.emit(event, [json!({ "done": index, "total": names.len(), "step": format!("update {name}") })]);
            let market_ready = *markets.entry(market).or_insert_with(|| {
                match run_step(&["plugin", "marketplace", "update", market]) {
                    Ok(_) => true,
                    Err(error) => { errors.push(error); false }
                }
            });
            let result = if reinstall {
                if !market_ready { continue; }
                let settings_path = store.join("settings.json");
                let before = read_json(&settings_path, json!({}))["enabledPlugins"][name].clone();
                let installed = read_json(&store.join("plugins/installed_plugins.json"), json!({}));
                let result = if installed["plugins"].get(name).is_some() {
                    run_step(&["plugin", "uninstall", name]).map(|_| ())
                } else { Ok(()) }.and_then(|()| run_step(&["plugin", "install", name]).map(|_| ()));
                let state = app.state::<Mutex<Accounts>>();
                let _accounts = state.lock().unwrap();
                let restore = read_strict(&settings_path, json!({})).and_then(|mut settings| {
                    let enabled = object(object(&mut settings).entry("enabledPlugins").or_insert_with(|| json!({})));
                    if before.is_null() { enabled.remove(name); } else { enabled.insert(name.clone(), before); }
                    crate::accounts::write_json(&settings_path, &settings)
                }).map_err(|e| e.to_string());
                result.and(restore)
            } else {
                run_step(&["plugin", "update", name]).map(|_| ())
            };
            if let Err(error) = result {
                errors.push(error);
            }
        }
        crate::activity::check_plugins(&store);
        Ok(errors)
    }).await.map_err(|e| e.to_string())?
}

fn validate_recommend(reply: Value, mcp: &Value, plugins: &Value) -> Result<Value> {
    if reply.as_object().is_none_or(|fields| fields.len() != 2) { return Err(crate::i18n::t("error.invalid-recommendation", &[]).into()); }
    for (field, known, states) in [("mcp", mcp, &["on", "auto", "delegates", "off"][..]), ("plugins", plugins, &["on", "auto", "off"][..])] {
        let items = reply[field].as_object().ok_or_else(|| crate::i18n::t("error.invalid-recommendation", &[]))?;
        for (name, item) in items {
            if is_frugal(name) || name == FRUGAL || known.get(name).is_none() || item.as_object().is_none_or(|fields| fields.len() != 2)
                || !item["state"].as_str().is_some_and(|state| states.contains(&state)) || !item["why"].as_str().is_some_and(|why| !why.trim().is_empty()) { return Err(crate::i18n::t("error.invalid-recommendation", &[]).into()); }
        }
    }
    Ok(reply)
}

#[tauri::command]
pub async fn recommend(app: AppHandle, task: String) -> Result<Value> {
    if task.trim().is_empty() || task.encode_utf16().count() > 2000 { return Err(crate::i18n::t("error.invalid-request", &[]).into()); }
    tauri::async_runtime::spawn_blocking(move || {
        let (mcp, plugins, catalog) = {
            let state = app.state::<Mutex<Accounts>>();
            let accounts = state.lock().unwrap();
            let settings = accounts.load();
            let tools = read_json(&accounts.home.join(".frugal/mcp-tools.json"), json!({}));
            let mut mcp = json!({});
            for (name, _) in settings["mcpTargets"].as_object().into_iter().flatten().chain(accounts.deck_servers().as_object().into_iter().flatten()) {
                if !is_frugal(name) { object(&mut mcp).insert(name.clone(), json!({ "tools": array(&tools[name]).iter().filter_map(|tool| tool["name"].as_str()).collect::<Vec<_>>() })); }
            }
            let plugins = json!(array(&list(&accounts)["plugins"]).iter().map(|plugin| (string(&plugin["id"]).to_owned(), plugin.clone())).collect::<serde_json::Map<_, _>>());
            (mcp, plugins, catalog_entries(&accounts).unwrap_or_default())
        };
        recommend_reply(&task, &mcp, &plugins, &catalog)
    }).await.map_err(|e| e.to_string())?
}

// The words of the task against each server's name and tool names and each plugin's name, tags and description, no model: what matches is turned on,
// the rest is left as it is.
fn recommend_reply(task: &str, mcp: &Value, plugins: &Value, catalog: &[Entry]) -> Result<Value> {
    let query = suggest::terms(task);
    let servers: Vec<Entry> = mcp.as_object().into_iter().flatten().map(|(name, server)| Entry {
        id: name.clone(), name: name.clone(), tags: Vec::new(), description: array(&server["tools"]).iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
    }).collect();
    let installed: Vec<Entry> = plugins.as_object().into_iter().flatten().map(|(id, plugin)| Entry {
        id: id.clone(), name: id.split('@').next().unwrap_or(id).to_owned(), description: string(&plugin["description"]).to_owned(),
        tags: catalog.iter().find(|entry| entry.id == *id).map(|entry| entry.tags.clone()).unwrap_or_default(),
    }).collect();
    let pick = |entries: &[Entry]| -> serde_json::Map<String, Value> {
        suggest::rank(entries, &query, 2).iter().map(|hit| (hit.id.clone(), json!({ "state": "on", "why": why(hit) }))).collect()
    };
    validate_recommend(json!({ "mcp": pick(&servers), "plugins": pick(&installed) }), mcp, plugins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::TempDir;

    #[test]
    fn only_old_orphan_markers_expire() {
        let now = 100_000_000;
        let boundary = 13_600_000;
        assert!(expired_orphan("13599999\n", now));
        for marker in [boundary.to_string(), (boundary + 1).to_string(), (now + 1).to_string(), String::new(), "invalid".into()] {
            assert!(!expired_orphan(&marker, now));
        }
    }

    #[test]
    fn marks_uninstalled_versions_and_leaves_installed_versions_untouched() {
        let temp = TempDir::new();
        let plugins = temp.0.join("plugins");
        let cache = plugins.join("cache").join("frugal").join("frugal");
        let orphan = cache.join("1.1.2");
        let installed = cache.join("1.1.7");
        for dir in [&orphan, &installed] { fs::create_dir_all(dir).unwrap(); }
        let registry = json!({"version": 2, "plugins": {"frugal@frugal": [{
            "installPath": "plugins/cache/frugal/frugal/1.1.7", "version": "1.1.7"
        }]}});
        fs::write(plugins.join("installed_plugins.json"), registry.to_string()).unwrap();
        let orphan_marker = orphan.join(".orphaned_at");
        let installed_marker = installed.join(".orphaned_at");
        let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
        clean_orphaned_versions(&temp.0);
        let marker = fs::read_to_string(&orphan_marker).unwrap().parse::<u128>().unwrap();
        let after = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
        assert!((before..=after).contains(&marker));
        assert!(installed.is_dir());
        assert!(!installed_marker.exists());

        for marker in [&orphan_marker, &installed_marker] { fs::write(marker, "0").unwrap(); }
        clean_orphaned_versions(&temp.0);
        assert!(!orphan.exists());
        assert_eq!(fs::read_to_string(installed_marker).unwrap(), "0");
    }

    #[test]
    fn plugin_states_and_chat_settings() {
        let states = json!({"a@m": "off", "b@m": "auto", "c@m": "on", "d@m": false, "frugal@frugal": "off"});
        assert_eq!(filter_states(&states), json!({"a@m": "off", "b@m": "auto"}));
        assert_eq!(enabled_plugins(&states, None), json!({"a@m": false, "b@m": true}));
        assert_eq!(enabled_plugins(&states, Some(&["b@m".into()])), json!({"a@m": false, "b@m": true}));
        assert_eq!(enabled_plugins(&states, Some(&[])), json!({"a@m": false, "b@m": false}));
        assert_eq!(filter_states(&Value::Null), json!({}));
        assert_eq!(enabled_plugins(&json!({"frugal@frugal": "off", "b@m": "auto"}), None), json!({"b@m": true}));
        let account = json!({"enabledPlugins": {"b@m": true, "x@builtin": true, "s@m": true, "frugal@frugal": true}});
        let store = json!({"enabledPlugins": {"s@m": true}});
        assert_eq!(chat_enabled_plugins(&states, None, &store, &account), json!({"a@m": false, "b@m": true, "x@builtin": false, "s@m": true}));
    }

    #[test]
    fn scoped_states_apply_workspace_and_group_lists() {
        let settings = json!({
            "pluginStates": {"a@m": "off", "b@m": "auto"},
            "pluginsOn": {"workspace:app": ["a@m", "b@m"], "group:api": ["c@m"]},
            "pluginsOff": {"group:api": ["b@m", "d@m"], "workspace:other": ["c@m"]}
        });
        assert_eq!(scoped_states(&settings, None, &[]), json!({"a@m": "off", "b@m": "auto"}));
        assert_eq!(scoped_states(&settings, None, &["App".into()]), json!({}));
        assert_eq!(scoped_states(&settings, Some("API"), &["App".into()]), json!({"b@m": "off", "d@m": "off"}));
        assert_eq!(scoped_states(&settings, Some("api"), &[]), json!({"a@m": "off", "b@m": "off", "d@m": "off"}));
        assert_eq!(scope_key(&json!({"workspace": "App"})).unwrap(), "workspace:app");
        assert_eq!(scope_key(&json!({"group": "Api"})).unwrap(), "group:api");
        assert!(scope_key(&json!({"folder": "C:/a"})).is_err());
    }

    #[test]
    fn shared_plugin_dirs_respect_states_and_install_paths() {
        let temp = TempDir::new();
        let settings_dir = temp.0.join("settings");
        let auto_dir = temp.0.join("auto");
        let excluded_dir = temp.0.join("excluded");
        for dir in [&settings_dir, &auto_dir, &excluded_dir] { std::fs::create_dir(dir).unwrap(); }
        let installed = json!({"plugins": {
            "settings@m": [{"installPath": temp.0.join("missing")}, {"installPath": settings_dir}, {"installPath": excluded_dir}],
            "duplicate@m": [{"installPath": settings_dir}],
            "off@m": [{"installPath": excluded_dir}],
            "auto@m": [{"installPath": auto_dir}],
            "frugal@frugal": [{"installPath": excluded_dir}],
            "missing@m": [{"installPath": temp.0.join("missing")}]
        }});
        let settings = json!({"enabledPlugins": {"settings@m": true, "duplicate@m": true, "off@m": true, "auto@m": true, "frugal@frugal": true, "missing@m": true}});
        let states = json!({"off@m": "off", "auto@m": "auto"});
        let expected = [auto_dir, settings_dir.clone()];
        let picked = ["auto@m".into()];
        for picked in [None, Some(picked.as_slice())] {
            let mut dirs = shared_plugin_dirs(&installed, &settings, &states, picked);
            dirs.sort();
            assert_eq!(dirs, expected);
        }
        assert_eq!(shared_plugin_dirs(&installed, &settings, &states, Some(&[])), [settings_dir]);
    }

    #[test]
    fn auto_cache_reuse_and_misses() {
        let settings = json!({"mcpAuto": ["z", "a", "z", "plugin:frugal:accounts"], "pluginStates": {"b@m": "auto", "c@m": "off", "frugal@frugal": "auto"}});
        let candidates = auto_candidates(&settings);
        assert_eq!(candidates, ["a", "b@m", "z"]);
        let entry = json!({"candidates": candidates, "picked": ["b@m"]});
        for resume in [false, true] {
            assert_eq!(auto_pick(&entry, &candidates, None, resume, || panic!("cache hit must never call haiku")).unwrap(), (vec!["b@m".to_owned()], false));
        }
        let pick = || Ok(json!({"picked": ["a"]}));
        assert_eq!(auto_pick(&entry, &candidates, Some("task"), false, pick).unwrap(), (vec!["a".to_owned()], true));
        assert_eq!(auto_pick(&entry, &["a".into()], None, false, pick).unwrap(), (vec!["a".to_owned()], true));
        assert_eq!(auto_pick(&Value::Null, &candidates, None, false, pick).unwrap(), (vec!["a".to_owned()], true));
        assert_eq!(auto_pick(&json!({"candidates": candidates, "picked": ["unknown"]}), &candidates, None, false, pick).unwrap(), (vec!["a".to_owned()], true));
        for entry in [Value::Null, json!({"candidates": ["old"], "picked": []})] {
            assert!(auto_pick(&entry, &candidates, None, true, || panic!("resume must never call haiku")).is_err());
        }
    }

    #[test]
    fn auto_picked_validation_and_failure() {
        let candidates = vec!["air".into(), "b@m".into()];
        assert_eq!(validate_picked(json!({"picked": ["b@m", "air"]}), &candidates).unwrap(), ["b@m", "air"]);
        assert!(validate_picked(json!({"picked": []}), &candidates).unwrap().is_empty());
        for reply in [json!({"picked": ["unknown"]}), json!({"picked": [false]}), json!({"picked": "air"}), json!({}), json!({"picked": [], "extra": true}), json!({"picked": ["plugin:frugal:accounts"]})] {
            assert!(validate_picked(reply, &candidates).is_err());
        }
        for error in ["Command timed out.", "Claude failed."] {
            let result = auto_pick(&Value::Null, &candidates, None, false, || Err(error.into()));
            assert_eq!(result.unwrap_err(), error);
        }
        assert_eq!(enabled_plugins(&json!({"b@m": "auto", "c@m": "off"}), None), json!({"b@m": true, "c@m": false}));
    }

    #[test]
    fn plugin_find_json_validation() {
        let catalog = json!({"a@m": "A", "frugal@frugal": "Frugal"});
        assert_eq!(validate_find(json!({"id": "a@m", "why": "fits"}), &catalog).unwrap()["id"], "a@m");
        assert!(validate_find(json!({"none": "no match"}), &catalog).is_ok());
        for reply in [json!({"id": "b@m", "why": "fits"}), json!({"id": "frugal@frugal", "why": "fits"}), json!({"id": "a@m", "why": 1}), json!({"none": ""}), json!({"none": "no", "id": "a@m"})] { assert!(validate_find(reply, &catalog).is_err()); }
        assert!(!valid_id("--help@m"));
    }

    #[test]
    fn recommend_json_validation() {
        let mcp = json!({"air": {}, "plugin:frugal:accounts": {}});
        let plugins = json!({"a@m": {}, "frugal@frugal": {}});
        for state in ["on", "auto", "delegates", "off"] { assert!(validate_recommend(json!({"mcp": {"air": {"state": state, "why": "fits"}}, "plugins": {}}), &mcp, &plugins).is_ok()); }
        for state in ["on", "auto", "off"] { assert!(validate_recommend(json!({"mcp": {}, "plugins": {"a@m": {"state": state, "why": "fits"}}}), &mcp, &plugins).is_ok()); }
        for reply in [json!({"mcp": {"unknown": {"state": "on", "why": "fits"}}, "plugins": {}}), json!({"mcp": {"plugin:frugal:accounts": {"state": "off", "why": "fits"}}, "plugins": {}}), json!({"mcp": {}, "plugins": {"frugal@frugal": {"state": "off", "why": "fits"}}}), json!({"mcp": {}, "plugins": {"a@m": {"state": "delegates", "why": "fits"}}}), json!({"mcp": [], "plugins": {}}), json!({"mcp": {"air": {"state": "on", "why": ""}}, "plugins": {}})] { assert!(validate_recommend(reply, &mcp, &plugins).is_err()); }
    }

    fn entry(id: &str, tags: &[&str], description: &str) -> Entry {
        Entry { id: id.into(), name: id.split('@').next().unwrap().into(), tags: tags.iter().map(|tag| (*tag).into()).collect(), description: description.into() }
    }

    #[test]
    fn find_matches_keywords_without_a_model() {
        let entries = [entry("figma@m", &["design"], "Read Figma designs"), entry("pr-review@m", &[], "Review pull requests on GitHub"), entry("unrelated@m", &[], "Something else")];
        let reply = find_reply(&entries, "review pull requests, work with Figma").unwrap();
        assert_eq!(reply["id"], "pr-review@m");
        assert!(reply["why"].as_str().unwrap().contains("review"));
        assert_eq!(reply["results"].as_array().unwrap().iter().map(|result| result["id"].as_str().unwrap()).collect::<Vec<_>>(), ["pr-review@m", "figma@m"]);
        assert_eq!(find_reply(&entries, "Pull request").unwrap()["id"], "pr-review@m");
        for request in ["kubernetes", "the and for"] { assert!(find_reply(&entries, request).unwrap()["none"].as_str().is_some_and(|none| !none.is_empty())); }
        assert!(find_reply(&[], "figma").unwrap()["none"].is_string());
    }

    #[test]
    fn recommend_turns_on_what_the_task_names() {
        let mcp = json!({"air": {"tools": ["search_flights"]}, "notes": {"tools": []}});
        let plugins = json!({"a@m": {"description": "Open Figma files"}, "b@m": {"description": "Other"}});
        let catalog = [entry("b@m", &["figma"], "Other")];
        let reply = recommend_reply("search flights, open Figma files", &mcp, &plugins, &catalog).unwrap();
        assert_eq!(reply["mcp"], json!({"air": {"state": "on", "why": reply["mcp"]["air"]["why"]}}));
        assert_eq!(reply["plugins"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a@m", "b@m"]);
        assert!(reply["plugins"]["a@m"]["why"].as_str().unwrap().contains("figma"));
        assert_eq!(recommend_reply("kubernetes", &mcp, &plugins, &catalog).unwrap(), json!({"mcp": {}, "plugins": {}}));
    }
}
