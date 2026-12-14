use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const NO_WINDOW: u32 = 0x0800_0000;

pub(crate) fn system32(exe: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join(exe)
}

pub(crate) fn home() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE").map(PathBuf::from).ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))
}

// Claude Code's config folders: ~/.claude and the ~/.claude-<name> of other accounts.
pub(crate) fn claude_dirs(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(home) else { return Vec::new() };
    entries.flatten().filter(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (name == ".claude" || name.starts_with(".claude-")) && entry.path().is_dir()
    }).map(|entry| entry.path()).collect()
}

pub(crate) fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path())
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for path in entries(dir) {
        if plain_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) { walk(&path, files) } else { files.push(path) }
    }
}

pub(crate) fn size(path: &Path) -> u64 {
    plain_metadata(path).map_or(0, |metadata| if metadata.is_dir() { dir_size(path) } else { metadata.len() })
}

// DirEntry::metadata comes with the directory listing on Windows, so old plugin caches with millions of files
// are not stat-ed one by one. Reparse points count as 0, like plain_metadata.
fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| match entry.metadata() {
        Ok(metadata) if metadata.file_attributes() & 0x400 != 0 => 0,
        Ok(metadata) if metadata.is_dir() => dir_size(&entry.path()),
        Ok(metadata) => metadata.len(),
        Err(_) => 0,
    }).sum()
}

// Every session on disk by id: its transcript in an account's projects/<project>/, the <id>/ folder beside it
// (subagents, tool results) and the Deck's archive copy, ~/.frugal-deck/archive/<path relative to home>.gz.
pub(crate) fn sessions(home: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut found: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for dir in claude_dirs(home) {
        sessions_in(&dir, &mut found);
    }
    let mut copies = Vec::new();
    walk(&home.join(".frugal-deck").join("archive"), &mut copies);
    for path in copies {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if let Some(id) = name.strip_suffix(".jsonl.gz") { found.entry(id.to_owned()).or_default().push(path); }
    }
    found
}

fn sessions_in(dir: &Path, found: &mut HashMap<String, Vec<PathBuf>>) {
    for project in entries(&dir.join("projects")).filter(|p| p.is_dir()) {
        for path in entries(&project) {
            if path.extension().is_some_and(|e| e == "jsonl") && path.is_file() {
                let id = path.file_stem().unwrap().to_string_lossy().into_owned();
                let paths = found.entry(id).or_default();
                let beside = path.with_extension("");
                if beside.is_dir() { paths.push(beside); }
                paths.push(path);
            }
        }
    }
}

pub(crate) fn read_json(file: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

pub(crate) fn write_json(file: &Path, value: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(file.parent().unwrap())?;
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(temporary, file)
}

pub(crate) fn consolidation_file(home: &Path) -> PathBuf {
    home.join(".frugal-deck").join("consolidation.json")
}

const INSTALLED_PLUGINS: &str = "plugins/installed_plugins.json";
const KNOWN_MARKETPLACES: &str = "plugins/known_marketplaces.json";
static CONSOLIDATION: Mutex<()> = Mutex::new(());

fn store_dir(home: &Path) -> PathBuf {
    home.join(".frugal-deck").join("store")
}

fn plugin_cache(dir: &Path) -> PathBuf {
    dir.join("plugins").join("cache")
}

fn desktop_config() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Claude/claude_desktop_config.json"))
}

fn account_label(dir: &Path, config: &Value) -> String {
    config["oauthAccount"]["emailAddress"].as_str().filter(|email| !email.is_empty())
        .map(str::to_owned).unwrap_or_else(|| dir.file_name().unwrap().to_string_lossy().into_owned())
}

fn same_path(left: &Path, right: &Path) -> bool {
    path_parts(left) == path_parts(right)
}

fn path_parts(path: &Path) -> Vec<String> {
    use std::path::{Component, Prefix};
    let mut normalized = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir if matches!(normalized.last(), Some(Component::Normal(_))) => { normalized.pop(); }
            Component::ParentDir if path.has_root() => {}
            Component::CurDir => {}
            _ => normalized.push(component),
        }
    }
    normalized.into_iter().map(|component| {
        if let Component::Prefix(prefix) = component {
            if let Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) = prefix.kind() {
                return char::from(drive).to_ascii_lowercase().to_string();
            }
        }
        component.as_os_str().to_string_lossy().to_lowercase()
    }).collect()
}

// ~/.claude is the main account, always there without an entry.
fn registered(accounts: &Value, dir: &Path) -> bool {
    dir.file_name().is_some_and(|name| name == ".claude") || accounts["accounts"].as_array().into_iter().flatten().any(|account| {
        account["config_dir"].as_str().is_some_and(|path| same_path(Path::new(path), dir))
    })
}

fn dotted_version(version: &str) -> Option<Vec<u64>> {
    if !version.bytes().all(|byte| byte == b'.' || byte.is_ascii_digit()) { return None; }
    let mut parts = version.split('.').map(str::parse).collect::<Result<Vec<u64>, _>>().ok()?;
    while parts.last() == Some(&0) { parts.pop(); }
    Some(parts)
}

fn newer_version(candidate: &str, current: &str) -> bool {
    version_order(candidate, current).is_gt()
}

fn version_order(left: &str, right: &str) -> std::cmp::Ordering {
    match (dotted_version(left), dotted_version(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => std::cmp::Ordering::Equal,
    }
}

fn stored_version<'a>(versions: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut latest = None;
    for version in versions {
        // An opaque version cannot safely be replaced by a numbered one.
        if dotted_version(version).is_none() { return Some(version); }
        if latest.is_none_or(|current| newer_version(version, current)) { latest = Some(version); }
    }
    latest
}

type Places = BTreeMap<String, Vec<Value>>;

fn plugin_name(id: &str) -> Option<&str> {
    id.rsplit_once('@').map(|(name, _)| name)
}

fn group_inventory(kind: &str, store: &Places, accounts: &Places) -> Vec<Value> {
    // Only what some account or Claude Desktop still has: a name only in the store has nothing to clean.
    accounts.keys().collect::<BTreeSet<_>>().into_iter().map(|name| {
        let exact = store.get(name);
        let stored = exact.or_else(|| {
            let plugin = (kind == "plugin").then(|| plugin_name(name)).flatten()?;
            store.iter().find(|(id, _)| plugin_name(id) == Some(plugin)).map(|(_, places)| places)
        }).map_or(&[][..], Vec::as_slice);
        let outside = accounts.get(name).map_or(&[][..], Vec::as_slice);
        let store_version = stored_version(stored.iter().filter_map(|place| place["version"].as_str()));
        // A plugin only enabled in settings (a builtin one) or whose cache folder is gone has nothing to copy.
        let importable = |place: &&Value| kind != "plugin" || place["importable"] == true;
        let newer = exact.is_some() && outside.iter().filter(importable).filter_map(|place| place["version"].as_str())
            .any(|version| store_version.is_none_or(|current| newer_version(version, current)));
        let (status, action) = if stored.is_empty() && !outside.iter().any(|place| importable(&place)) { ("can't import", "keep") }
            else if stored.is_empty() { ("not in store", "import") }
            else if newer { ("newer in account", "import") }
            else { ("in store", "remove") };
        let action = if !outside.is_empty() && outside.iter().all(|place| place["scope"] == "desktop") {
            "keep"
        } else { action };
        json!({ "kind": kind, "name": name, "store_version": store_version,
            "places": stored.iter().chain(outside).collect::<Vec<_>>(), "status": status, "action": action })
    }).collect()
}

fn plugin_places(dir: &Path, account: &str, places: &mut Places) -> Value {
    let installed = read_json(&dir.join(INSTALLED_PLUGINS)).unwrap_or_default();
    let settings = read_json(&dir.join("settings.json")).unwrap_or_default();
    let plugins = installed["plugins"].as_object();
    let enabled = settings["enabledPlugins"].as_object();
    for name in plugins.into_iter().flat_map(Map::keys).chain(enabled.into_iter().flat_map(Map::keys)).collect::<BTreeSet<_>>() {
        let mut found = false;
        for entry in installed["plugins"][name].as_array().into_iter().flatten() {
            let importable = importable_cache(dir, name, entry).is_some();
            let mut place = json!({ "account": account, "dir": dir, "scope": entry["scope"].as_str().unwrap_or("user"),
                "version": entry["version"].as_str(), "importable": importable });
            if let Some(path) = entry["projectPath"].as_str() { place["projectPath"] = json!(path); }
            if let Some(enabled) = settings["enabledPlugins"][name].as_bool() { place["enabled"] = json!(enabled); }
            places.entry(name.clone()).or_default().push(place);
            found = true;
        }
        if !found {
            places.entry(name.clone()).or_default().push(json!({ "account": account, "dir": dir, "scope": "user",
                "version": null, "enabled": settings["enabledPlugins"][name].as_bool() }));
        }
    }
    installed
}

fn mcp_places(servers: &Value, dir: &Path, account: &str, scope: &str, project: Option<&str>, places: &mut Places) {
    for (name, server) in servers.as_object().into_iter().flatten() {
        let detail: Map<String, Value> = ["type", "url", "command"].into_iter()
            .filter_map(|key| server[key].as_str().map(|value| (key.to_owned(), json!(value)))).collect();
        let mut place = json!({ "account": account, "dir": dir, "scope": scope, "detail": detail });
        if let Some(project) = project { place["projectPath"] = json!(project); }
        places.entry(name.clone()).or_default().push(place);
    }
}

fn is_temporary_clone(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"temp_git_")
}

fn cache_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> {
    entries(&plugin_cache(dir)).filter(|path| path.is_dir())
        .flat_map(|market| {
            let temporary = market.file_name().is_some_and(is_temporary_clone);
            let versions = (!temporary).then(|| entries(&market).filter(|path| path.is_dir())
                .flat_map(|plugin| entries(&plugin).filter(|path| path.is_dir())));
            versions.into_iter().flatten().chain(temporary.then_some(market))
        })
}

fn cache_referenced(installed: &Value, dir: &Path, cache: &Path) -> bool {
    installed["plugins"].as_object().into_iter().flat_map(Map::values)
        .flat_map(|entries| entries.as_array().into_iter().flatten())
        .any(|entry| entry_uses_cache(entry, dir, cache))
}

fn entry_uses_cache(entry: &Value, dir: &Path, cache: &Path) -> bool {
    entry["installPath"].as_str().is_some_and(|path| path_parts(&dir.join(path)).starts_with(&path_parts(cache)))
}

#[tauri::command]
pub(crate) async fn inventory() -> Value {
    let (mut store_plugins, mut plugins, mut store_mcp, mut mcp) = (Places::new(), Places::new(), Places::new(), Places::new());
    let (mut accounts, mut copies, mut transcripts) = (Vec::new(), Vec::new(), Vec::new());
    if let Ok(home) = home() {
        let store = store_dir(&home);
        let known_accounts = read_json(&home.join(".frugal/accounts.json")).unwrap_or_default();
        let mut found_sessions = sessions(&home);
        sessions_in(&store, &mut found_sessions);
        let mut dirs = claude_dirs(&home);
        dirs.sort();
        for dir in std::iter::once(store.clone()).chain(dirs) {
            let config = read_json(&dir.join(".claude.json")).unwrap_or_default();
            let is_store = dir == store;
            let account = if is_store { "Deck store".to_owned() } else { account_label(&dir, &config) };
            let installed = plugin_places(&dir, &account, if is_store { &mut store_plugins } else { &mut plugins });
            let places = if is_store { &mut store_mcp } else { &mut mcp };
            mcp_places(&config["mcpServers"], &dir, &account, "user", None, places);
            for (project, config) in config["projects"].as_object().into_iter().flatten() {
                mcp_places(&config["mcpServers"], &dir, &account, "project", Some(project), places);
            }
            if !is_store && config["oauthAccount"].is_object() {
                let registered = registered(&known_accounts, &dir);
                accounts.push(json!({ "kind": "account", "name": dir.file_name().map(|name| name.to_string_lossy()), "account": account, "dir": dir,
                    "registered": registered, "action": if registered { "keep" } else { "import" } }));
            }
            let (count, bytes) = found_sessions.values().fold((0, 0), |(count, bytes), paths| {
                let mut paths = paths.iter().filter(|path| path.starts_with(&dir)).peekable();
                (count + usize::from(paths.peek().is_some()), bytes + paths.map(|path| size(path)).sum::<u64>())
            });
            if dir.is_dir() {
                transcripts.push(json!({ "kind": "sessions", "name": dir, "account": account, "dir": dir,
                    "count": count, "bytes": bytes, "action": "keep" }));
            }
            for path in cache_dirs(&dir).filter(|path| !cache_referenced(&installed, &dir, path)) {
                // No size: walking millions of cached files took minutes.
                copies.push(json!({ "kind": "copy", "name": path, "account": account, "dir": dir, "action": "remove" }));
            }
        }
    }
    if let Some(file) = desktop_config() {
        if let Some(config) = read_json(&file) {
            mcp_places(&config["mcpServers"], file.parent().unwrap(), "Claude Desktop", "desktop", None, &mut mcp);
        }
    }
    json!({ "plugins": group_inventory("plugin", &store_plugins, &plugins), "mcp": group_inventory("mcp", &store_mcp, &mcp),
        "accounts": accounts, "copies": copies, "sessions": transcripts })
}

pub(crate) fn remove(path: &Path, errors: &mut Vec<String>) {
    let result = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    if let Err(error) = result {
        if error.kind() != std::io::ErrorKind::NotFound { errors.push(path_error(path, error)); }
    }
}

pub(crate) fn path_error(path: &Path, error: impl std::fmt::Display) -> String {
    crate::i18n::t("setup.error.path", &[("path", &path.display()), ("error", &error)])
}

fn plain_metadata(path: &Path) -> std::io::Result<fs::Metadata> {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(std::io::Error::new(ErrorKind::InvalidInput, crate::i18n::t("error.reparse-point", &[])));
    }
    Ok(metadata)
}

pub(crate) fn safe_relative<'a>(home: &Path, path: &'a Path) -> Result<&'a Path, String> {
    let relative = path.strip_prefix(home).map_err(|_| crate::i18n::t("error.outside-user-folder", &[("path", &path.display())]))?;
    let mut current = home.to_path_buf();
    for component in relative.components() {
        let name = component.as_os_str().to_string_lossy();
        if !matches!(component, std::path::Component::Normal(_)) || name.contains([':', '\r', '\n'])
            || name.ends_with(['.', ' ']) {
            return Err(crate::i18n::t("error.unsafe-path", &[("path", &path.display())]));
        }
        current.push(component);
        match plain_metadata(&current) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(path_error(&current, error)),
        }
    }
    if relative.as_os_str().is_empty() { return Err(crate::i18n::t("error.expected-path-below-user-folder", &[("path", &path.display())])); }
    Ok(relative)
}

fn load_config(home: &Path, path: &Path) -> Result<Value, String> {
    safe_relative(home, path)?;
    match fs::metadata(path) {
        Ok(_) => read_json(path).filter(Value::is_object).ok_or_else(|| crate::i18n::t("error.expected-json-object", &[("path", &path.display())])),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(path_error(path, error)),
    }
}

fn config_map<'a>(config: &'a Value, key: &str) -> Result<Option<&'a Map<String, Value>>, String> {
    config.get(key).map(|value| value.as_object().ok_or_else(|| crate::i18n::t("error.config-value-not-json-object", &[("key", &key)]))).transpose()
}

fn put_config_key(config: &mut Value, key: &str, name: &str, value: Value) -> Result<(), String> {
    if config_map(config, key)?.is_none() { config[key] = json!({}); }
    config[key][name] = value;
    Ok(())
}

fn drop_config_key(config: &mut Value, key: &str, name: &str) -> Result<Option<Value>, String> {
    config_map(config, key)?;
    Ok(config.get_mut(key).and_then(Value::as_object_mut).and_then(|map| map.remove(name)))
}

fn installed_config(home: &Path, dir: &Path) -> Result<Value, String> {
    let file = dir.join(INSTALLED_PLUGINS);
    let config = load_config(home, &file)?;
    for entries in config_map(&config, "plugins")?.into_iter().flat_map(Map::values) {
        if !entries.as_array().is_some_and(|entries| entries.iter().all(|entry| {
            entry.is_object() && entry["installPath"].as_str().is_some_and(|path| !path.is_empty())
        })) {
            return Err(crate::i18n::t("error.expected-plugin-installation-entries", &[("path", &file.display())]));
        }
    }
    Ok(config)
}

fn cache_suffix<'a>(dir: &Path, path: &'a Path) -> Option<&'a Path> {
    let root = plugin_cache(dir);
    let suffix = path.strip_prefix(root).ok()?;
    use std::path::Component::Normal;
    let mut parts = suffix.components();
    let Normal(market) = parts.next()? else { return None; };
    let valid = if is_temporary_clone(market) { parts.next().is_none() }
        else { matches!((parts.next(), parts.next(), parts.next()), (Some(Normal(_)), Some(Normal(_)), None)) };
    valid.then_some(suffix)
}

fn cache_for_plugin(market: &str, plugin: &str, version: &str) -> Result<PathBuf, String> {
    let mut path = PathBuf::new();
    for part in [market, plugin, version] {
        let mut components = Path::new(part).components();
        if components.next() != Some(std::path::Component::Normal(part.as_ref())) || components.next().is_some() {
            return Err(crate::i18n::t("error.invalid-plugin-cache-component", &[("part", &part)]));
        }
        path.push(part);
    }
    Ok(path)
}

fn importable_cache(dir: &Path, id: &str, entry: &Value) -> Option<PathBuf> {
    let (plugin, market) = id.rsplit_once('@')?;
    let suffix = cache_for_plugin(market, plugin, entry["version"].as_str()?).ok()?;
    let path = dir.join(entry["installPath"].as_str()?);
    (same_path(&path, &plugin_cache(dir).join(suffix)) && path.is_dir()).then_some(path)
}

#[derive(Default)]
struct ConsolidationEdit {
    account: String,
    writes: Vec<(PathBuf, Value)>,
    copies: Vec<(PathBuf, PathBuf)>,
    removals: Vec<PathBuf>,
}

fn normalize_path_field(value: &mut Value, field: &str) -> bool {
    let Some(Value::String(path)) = value.get_mut(field) else { return false };
    if !path.contains('/') { return false; }
    *path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
    true
}

fn plan_store_paths(home: &Path) -> Result<Vec<ConsolidationEdit>, String> {
    let store = store_dir(home);
    let mut edit = ConsolidationEdit { account: "Deck store".into(), ..Default::default() };

    let mut installed = installed_config(home, &store)?;
    let mut changed = false;
    for entries in installed.get_mut("plugins").and_then(Value::as_object_mut).into_iter().flat_map(Map::values_mut) {
        for entry in entries.as_array_mut().unwrap() {
            changed |= normalize_path_field(entry, "installPath");
        }
    }
    if changed { edit.writes.push((store.join(INSTALLED_PLUGINS), installed)); }

    let file = store.join(KNOWN_MARKETPLACES);
    let mut known = load_config(home, &file)?;
    let mut changed = false;
    for entry in known.as_object_mut().unwrap().values_mut() {
        changed |= normalize_path_field(entry, "installLocation");
    }
    if changed { edit.writes.push((file, known)); }
    Ok(if edit.writes.is_empty() { Vec::new() } else { vec![edit] })
}

fn plan_plugin(home: &Path, dirs: &[PathBuf], name: &str, import: bool) -> Result<Vec<ConsolidationEdit>, String> {
    let store = store_dir(home);
    let mut saved = if import { installed_config(home, &store)? } else { Value::Null };
    let store_entries = saved["plugins"][name].as_array();
    let store_version = stored_version(store_entries.into_iter().flatten().filter_map(|entry| entry["version"].as_str()));
    let mut source: Option<(PathBuf, Value)> = None;
    let mut edits = Vec::new();
    for dir in dirs {
        let mut edit = ConsolidationEdit { account: account_label(dir, &read_json(&dir.join(".claude.json")).unwrap_or_default()), ..Default::default() };
        let mut installed = installed_config(home, dir)?;
        if let Some(removed) = drop_config_key(&mut installed, "plugins", name)? {
            let removed = removed.as_array().unwrap();
            for entry in removed {
                if let Some(version) = entry["version"].as_str().filter(|_| import && importable_cache(dir, name, entry).is_some()) {
                    if store_version.is_none_or(|current| newer_version(version, current))
                        && source.as_ref().is_none_or(|(_, entry)| version_order(version, entry["version"].as_str().unwrap()).is_gt()) {
                        source = Some((dir.clone(), entry.clone()));
                    }
                }
            }
            for cache in cache_dirs(dir) {
                if removed.iter().any(|entry| entry_uses_cache(entry, dir, &cache)) {
                    edit.removals.push(cache);
                }
            }
            edit.writes.push((dir.join(INSTALLED_PLUGINS), installed));
        }
        let file = dir.join("settings.json");
        let mut settings = load_config(home, &file)?;
        if drop_config_key(&mut settings, "enabledPlugins", name)?.is_some() {
            edit.writes.push((file, settings));
        }
        if !edit.writes.is_empty() { edits.push(edit); }
    }
    if import {
        let mut edit = ConsolidationEdit { account: "Deck store".into(), ..Default::default() };
        if let Some((dir, mut entry)) = source {
            let (plugin, market) = name.rsplit_once('@').ok_or_else(|| crate::i18n::t("error.expected-plugin-marketplace", &[]))?;
            let suffix = cache_for_plugin(market, plugin, entry["version"].as_str().unwrap())?;
            let destination = plugin_cache(&store).join(&suffix);
            safe_relative(home, &destination)?;
            if destination.is_dir() {
                inspect_tree(&destination).map_err(|error| path_error(&destination, error))?;
            } else {
                let source = entry["installPath"].as_str().map(|path| dir.join(path)).ok_or_else(|| crate::i18n::t("error.plugin-has-no-install-path", &[]))?;
                if !same_path(&source, &plugin_cache(&dir).join(&suffix)) || !source.is_dir() {
                    return Err(crate::i18n::t("error.invalid-plugin-cache-version-directory", &[("path", &source.display())]));
                }
                edit.copies.push((source, destination.clone()));
            }
            entry["scope"] = json!("user");
            entry["installPath"] = json!(destination);
            normalize_path_field(&mut entry, "installPath");
            entry.as_object_mut().unwrap().remove("projectPath");
            put_config_key(&mut saved, "plugins", name, json!([entry]))?;
            saved["version"] = json!(2);
            edit.writes.push((store.join(INSTALLED_PLUGINS), saved));

            let location = Path::new("plugins").join("marketplaces").join(market);
            let destination = store.join(&location);
            safe_relative(home, &destination)?;
            let file = store.join(KNOWN_MARKETPLACES);
            let mut known = load_config(home, &file)?;
            if known.get(market).is_none() || !destination.is_dir() {
                let source = load_config(home, &dir.join(KNOWN_MARKETPLACES))?;
                let mut marketplace = known.get(market).or_else(|| source.get(market)).filter(|entry| entry.is_object())
                    .cloned().ok_or_else(|| crate::i18n::t("error.missing-marketplace-entry", &[("market", &market)]))?;
                marketplace["installLocation"] = json!(destination);
                normalize_path_field(&mut marketplace, "installLocation");
                if known.get(market) != Some(&marketplace) {
                    known[market] = marketplace;
                    edit.writes.push((file, known));
                }
                let source = dir.join(location);
                if !destination.is_dir() {
                    if !source.is_dir() { return Err(crate::i18n::t("error.marketplace-directory-missing", &[("path", &source.display())])); }
                    edit.copies.push((source, destination));
                }
            }
        } else if !store_entries.is_some_and(|entries| !entries.is_empty()) {
            return Err(crate::i18n::t("error.plugin-no-installed-entry", &[]));
        }
        let file = store.join("settings.json");
        let mut settings = load_config(home, &file)?;
        if settings["enabledPlugins"][name] != true {
            put_config_key(&mut settings, "enabledPlugins", name, json!(true))?;
            edit.writes.push((file, settings));
        }
        edits.insert(0, edit);
    }
    Ok(edits)
}

fn plan_mcp(home: &Path, dirs: &[PathBuf], name: &str, import: bool) -> Result<Vec<ConsolidationEdit>, String> {
    let mut source = None;
    let mut edits = Vec::new();
    for dir in dirs {
        let file = dir.join(".claude.json");
        let mut config = load_config(home, &file)?;
        let account = account_label(dir, &config);
        let mut removed = Vec::new();
        removed.extend(drop_config_key(&mut config, "mcpServers", name)?);
        config_map(&config, "projects")?;
        if let Some(projects) = config.get_mut("projects").and_then(Value::as_object_mut) {
            for project in projects.values_mut() {
                removed.extend(drop_config_key(project, "mcpServers", name)?);
            }
        }
        if !removed.is_empty() {
            if source.is_none() { source = removed.into_iter().find(Value::is_object); }
            edits.push(ConsolidationEdit { account, writes: vec![(file, config)], ..Default::default() });
        }
    }
    if import {
        let file = store_dir(home).join(".claude.json");
        let mut config = load_config(home, &file)?;
        if !config_map(&config, "mcpServers")?.is_some_and(|servers| servers.contains_key(name)) {
            let server = source.or_else(|| {
                let desktop = read_json(&desktop_config()?)?;
                desktop["mcpServers"][name].as_object().map(|server| Value::Object(server.clone()))
            }).ok_or_else(|| crate::i18n::t("error.mcp-no-config-to-import", &[]))?;
            put_config_key(&mut config, "mcpServers", name, server)?;
            edits.insert(0, ConsolidationEdit { account: "Deck store".into(), writes: vec![(file, config)], ..Default::default() });
        }
    }
    Ok(edits)
}

fn plan_account(home: &Path, dirs: &[PathBuf], name: &str) -> Result<Vec<ConsolidationEdit>, String> {
    let dir = dirs.iter().find(|dir| dir.file_name().is_some_and(|folder| folder == name)).ok_or_else(|| crate::i18n::t("error.unknown-account", &[]))?;
    let config = load_config(home, &dir.join(".claude.json"))?;
    if !config["oauthAccount"].is_object() { return Err(crate::i18n::t("error.account-signed-out", &[])); }
    let file = home.join(".frugal/accounts.json");
    let mut accounts = load_config(home, &file)?;
    if registered(&accounts, dir) { return Ok(Vec::new()); }
    let id = name.strip_prefix(".claude-").unwrap_or("main");
    let account = account_label(dir, &config);
    if accounts.get("accounts").is_none() { accounts["accounts"] = json!([]); }
    let entries = accounts["accounts"].as_array_mut().ok_or_else(|| crate::i18n::t("error.accounts-not-array", &[]))?;
    if id.is_empty() || entries.iter().any(|entry| entry["id"] == id) {
        return Err(crate::i18n::t("error.unavailable-account-id", &[("id", &id)]));
    }
    entries.push(json!({ "id": id, "kind": "claude", "enabled": true, "used": 0, "day": "", "config_dir": dir }));
    Ok(vec![ConsolidationEdit { account, writes: vec![(file, accounts)], ..Default::default() }])
}

fn plan_consolidation(home: &Path, dirs: &[PathBuf], kind: &str, name: &str, action: &str) -> Result<Vec<ConsolidationEdit>, String> {
    match (kind, action) {
        ("plugin", "remove" | "import") => plan_plugin(home, dirs, name, action == "import"),
        ("mcp", "remove" | "import") => plan_mcp(home, dirs, name, action == "import"),
        ("account", "import") => plan_account(home, dirs, name),
        ("copy" | "sessions", "remove") => plan_file_removal(home, dirs, kind, name),
        _ => Err(crate::i18n::t("error.invalid-consolidation-action", &[("kind", &kind), ("action", &action)])),
    }
}

fn plan_file_removal(home: &Path, dirs: &[PathBuf], kind: &str, name: &str) -> Result<Vec<ConsolidationEdit>, String> {
    let store = store_dir(home);
    let path = Path::new(name);
    safe_relative(home, path)?;
    let dir = dirs.iter().chain(std::iter::once(&store)).find(|dir| {
        if kind == "copy" { cache_suffix(dir, path).is_some() } else { dir.as_path() == path }
    }).ok_or_else(|| crate::i18n::t("error.unknown-account-or-cache-path", &[]))?;
    let removals = if kind == "copy" {
        if cache_referenced(&installed_config(home, dir)?, dir, path) { return Err(crate::i18n::t("error.plugin-cache-in-use", &[])); }
        if !path.is_dir() { return Err(crate::i18n::t("error.plugin-cache-directory-missing", &[])); }
        vec![path.to_path_buf()]
    } else {
        let mut found = sessions(home);
        sessions_in(&store, &mut found);
        found.into_values().flatten().filter(|path| path.starts_with(dir)).collect()
    };
    let account = if dir == &store { "Deck store".into() } else { account_label(dir, &read_json(&dir.join(".claude.json")).unwrap_or_default()) };
    Ok(vec![ConsolidationEdit { account, removals, ..Default::default() }])
}

fn validate_edits(home: &Path, edits: &[ConsolidationEdit]) -> Result<(), String> {
    for edit in edits {
        for (path, _) in &edit.writes {
            safe_relative(home, path)?;
            safe_relative(home, &path.with_extension("json.tmp"))?;
        }
        for (source, target) in &edit.copies {
            safe_relative(home, source)?;
            safe_relative(home, target)?;
            inspect_tree(source).map_err(|error| path_error(source, error))?;
        }
        for path in &edit.removals {
            safe_relative(home, path)?;
            inspect_tree(path).map_err(|error| path_error(path, error))?;
        }
    }
    Ok(())
}

fn inspect_tree(path: &Path) -> std::io::Result<()> {
    if plain_metadata(path)?.is_dir() {
        for entry in fs::read_dir(path)? { inspect_tree(&entry?.path())?; }
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source = entry.path();
        let target = destination.join(entry.file_name());
        if plain_metadata(&source)?.is_dir() {
            fs::create_dir(&target)?;
            copy_tree(&source, &target)?;
        } else {
            fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

fn copy_directory(home: &Path, source: &Path, destination: &Path) -> Result<(), String> {
    safe_relative(home, source)?;
    safe_relative(home, destination)?;
    fs::create_dir_all(destination.parent().unwrap()).map_err(|error| path_error(destination, error))?;
    let scratch = consolidation_scratch(home)?;
    if let Err(error) = copy_tree(source, &scratch).and_then(|()| fs::rename(&scratch, destination)) {
        let mut errors = vec![path_error(destination, error)];
        remove(&scratch, &mut errors);
        return Err(errors.join("\n"));
    }
    Ok(())
}

fn consolidation_scratch(home: &Path) -> Result<PathBuf, String> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?.as_nanos();
    let path = home.join(".frugal-deck").join("backups").join(format!(".consolidate-{}-{stamp}", std::process::id()));
    safe_relative(home, &path)?;
    fs::create_dir(&path).map_err(|error| path_error(&path, error))?;
    Ok(path)
}

pub(crate) fn create_zip(home: &Path, zip: &Path, list_file: &Path, list: &[String]) -> Result<(), String> {
    fs::write(list_file, list.join("\n")).map_err(|error| path_error(list_file, error))?;
    let output = Command::new(system32("tar.exe")).arg("-a").arg("-c").arg("-f").arg(zip)
        .arg("-C").arg(home).arg("-T").arg(list_file).creation_flags(NO_WINDOW).output();
    let _ = fs::remove_file(list_file);
    let output = output.map_err(|error| crate::i18n::t("error.backup-could-not-start", &[("error", &error)]))?;
    if !output.status.success() {
        let _ = fs::remove_file(zip);
        return Err(crate::i18n::t("error.backup-failed", &[("error", &String::from_utf8_lossy(&output.stderr).trim())]));
    }
    Ok(())
}

fn cache_in_store(home: &Path, path: &Path) -> Option<PathBuf> {
    let name = path.strip_prefix(home).ok()?.components().next()?.as_os_str().to_str()?;
    if name != ".claude" && !name.starts_with(".claude-") { return None; }
    let suffix = cache_suffix(&home.join(name), path).filter(|suffix| suffix.components().count() == 3)?;
    Some(plugin_cache(&store_dir(home)).join(suffix))
}

fn usable_cache(home: &Path, path: &Path) -> bool {
    safe_relative(home, path).is_ok() && path.is_dir() && inspect_tree(path).is_ok()
}

fn consolidation_manifest(home: &Path) -> Result<Value, String> {
    let file = consolidation_file(home);
    let mut manifest = load_config(home, &file)?;
    if manifest.get("backups").is_none() { manifest["backups"] = json!([]); }
    if !manifest["backups"].is_array() { return Err(crate::i18n::t("error.expected-backups-array", &[("path", &file.display())])); }
    Ok(manifest)
}

fn save_consolidation_json(home: &Path, file: &Path, value: &Value) -> Result<(), String> {
    safe_relative(home, file)?;
    safe_relative(home, &file.with_extension("json.tmp"))?;
    write_json(file, value).map_err(|error| path_error(file, error))
}

#[tauri::command]
pub(crate) async fn consolidate(app: tauri::AppHandle, actions: Value) -> Result<Value, String> {
    use tauri::Emitter as _;
    let _lock = CONSOLIDATION.lock().map_err(|error| error.to_string())?;
    // Steps for a progress bar: the backup, then one per picked item; removing an old copy can take minutes.
    let progress = |done: usize, total: usize, step: String| { let _ = app.emit("consolidate:progress", json!([{ "done": done, "total": total, "step": step }])); };
    let home = home()?;
    let store = store_dir(&home);
    let mut dirs = claude_dirs(&home);
    dirs.sort();
    let mut errors = Vec::new();
    let mut plans = Vec::new();
    let mut seen = HashSet::new();
    for item in actions.as_array().ok_or_else(|| crate::i18n::t("error.expected-consolidation-actions-array", &[]))? {
        let (Some(kind), Some(name), Some(action)) = (item["kind"].as_str(), item["name"].as_str(), item["action"].as_str()) else {
            errors.push(crate::i18n::t("error.incomplete-consolidation-action", &[]));
            continue;
        };
        if action == "keep" && matches!(kind, "plugin" | "mcp" | "account" | "copy" | "sessions") { continue; }
        if !seen.insert((kind, name)) {
            errors.push(crate::i18n::t("error.duplicate-consolidation-action", &[("kind", &kind), ("name", &name)]));
            continue;
        }
        match plan_consolidation(&home, &dirs, kind, name, action).and_then(|edits| {
            validate_edits(&home, &edits)?;
            Ok(edits)
        }) {
            Ok(edits) => plans.push((kind, name, action, edits)),
            Err(error) => errors.push(format!("{kind} {name}: {error}")),
        }
    }
    // Imports establish store references before checking the selected orphan copies again.
    plans.sort_by_key(|(kind, _, _, _)| *kind == "copy");
    if !plans.is_empty() {
        match plan_store_paths(&home).and_then(|edits| {
            validate_edits(&home, &edits)?;
            Ok(edits)
        }) {
            Ok(edits) if !edits.is_empty() => plans.insert(0, ("plugin", "Store paths", "normalize", edits)),
            Ok(_) => {}
            Err(error) => errors.push(format!("Store paths: {error}")),
        }
    }
    let store_removals: HashSet<_> = plans.iter().flat_map(|(_, _, _, edits)| edits)
        .flat_map(|edit| &edit.removals).filter(|path| path.starts_with(&store)).collect();
    let store_copies: HashSet<_> = plans.iter().flat_map(|(_, _, _, edits)| edits)
        .flat_map(|edit| edit.copies.iter().map(|(_, target)| target)).collect();
    let mut archived = BTreeSet::new();
    let mut created = BTreeSet::new();
    let mut changes = Vec::new();
    for (kind, name, action, edits) in &plans {
        for edit in edits {
            let mut paths = Vec::new();
            for (path, _) in &edit.writes {
                let relative = safe_relative(&home, path)?;
                paths.push(relative);
                if path.exists() { archived.insert(path.clone()); }
                else { created.insert(path.clone()); }
            }
            for (_, target) in &edit.copies {
                paths.push(safe_relative(&home, target)?);
                if !target.exists() { created.insert(target.clone()); }
            }
            for path in &edit.removals {
                paths.push(safe_relative(&home, path)?);
                let same_in_store = cache_in_store(&home, path).is_some_and(|store_path| {
                    !store_removals.contains(&store_path) && (usable_cache(&home, &store_path) || store_copies.contains(&store_path))
                });
                // Old plugin copies are unused downloads with up to millions of files: zipping them stalled the setup.
                if *kind != "copy" && !same_in_store { archived.insert(path.clone()); }
            }
            if !paths.is_empty() {
                let action = if *action == "import" && *kind != "account" && !home.join(paths[0]).starts_with(&store) {
                    "remove"
                } else { action };
                changes.push(json!({ "action": action, "kind": kind, "name": name, "account": edit.account, "paths": paths }));
            }
        }
    }
    if plans.iter().any(|(kind, _, _, _)| *kind == "mcp") {
        if let Some(file) = desktop_config().filter(|path| path.is_file()) {
            if let Ok(relative) = safe_relative(&home, &file) {
                changes.push(json!({ "action": "keep", "kind": "mcp", "name": "Claude Desktop", "account": "Claude Desktop", "paths": [relative] }));
                archived.insert(file);
            }
        }
    }
    if changes.is_empty() {
        return Ok(json!({ "zip": null, "applied": plans.len(), "errors": errors }));
    }

    let mut manifest = consolidation_manifest(&home)?;
    let backup_dir = home.join(".frugal-deck").join("backups");
    safe_relative(&home, &backup_dir)?;
    fs::create_dir_all(&backup_dir).map_err(|error| path_error(&backup_dir, error))?;
    let created_at = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?.as_secs();
    let (zip, list_file) = (created_at..).map(|second| {
        let zip = backup_dir.join(format!("consolidate-{second}.zip"));
        let list = zip.with_extension("txt");
        (zip, list)
    }).find(|(zip, list)| !zip.exists() && !list.exists()).unwrap();
    let zip_relative = safe_relative(&home, &zip)?;
    safe_relative(&home, &list_file)?;
    let total = plans.len() + 1;
    progress(0, total, "Backing up".to_owned());
    let mut list = Vec::new();
    for path in &archived {
        inspect_tree(path).map_err(|error| path_error(path, error))?;
        let relative = safe_relative(&home, path)?;
        list.push(format!("./{}", relative.to_string_lossy().replace('\\', "/")));
    }
    create_zip(&home, &zip, &list_file, &list)?;
    manifest["backups"].as_array_mut().unwrap().push(json!({ "zip": zip_relative, "created": created_at, "changes": changes }));
    save_consolidation_json(&home, &consolidation_file(&home), &manifest)?;

    let mut applied = 0;
    for (index, (kind, name, action, _)) in plans.into_iter().enumerate() {
        progress(index + 1, total, format!("{action} {kind} {name}"));
        let result = (|| {
            let edits = if action == "normalize" { plan_store_paths(&home)? }
                else { plan_consolidation(&home, &dirs, kind, name, action)? };
            for edit in edits {
                for (source, target) in edit.copies {
                    if !created.contains(&target) { return Err(crate::i18n::t("error.unplanned-copy", &[("path", &target.display())])); }
                    copy_directory(&home, &source, &target)?;
                }
                for (file, config) in edit.writes {
                    if !archived.contains(&file) && !created.contains(&file) { return Err(crate::i18n::t("error.file-not-backed-up", &[("path", &file.display())])); }
                    save_consolidation_json(&home, &file, &config)?;
                }
                for path in edit.removals {
                    safe_relative(&home, &path)?;
                    if let Some(dir) = dirs.iter().find(|dir| cache_suffix(dir, &path).is_some()) {
                        if cache_referenced(&installed_config(&home, dir)?, dir, &path) { continue; }
                    }
                    let mut errors = Vec::new();
                    if archived.contains(&path) {
                        remove(&path, &mut errors);
                    } else {
                        if kind != "copy" && !cache_in_store(&home, &path).is_some_and(|store_path| usable_cache(&home, &store_path)) {
                            return Err(crate::i18n::t("error.path-not-backed-up", &[("path", &path.display())]));
                        }
                        // Stage the removal so it cannot leave a partial cache at its original path.
                        let scratch = consolidation_scratch(&home)?;
                        let moved = fs::rename(&path, scratch.join("cache"));
                        remove(&scratch, &mut errors);
                        moved.map_err(|error| path_error(&path, error))?;
                    }
                    if !errors.is_empty() { return Err(errors.join("\n")); }
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => applied += 1,
            Err(error) => errors.push(format!("{kind} {name}: {error}")),
        }
    }
    Ok(json!({ "zip": zip, "applied": applied, "errors": errors }))
}

#[tauri::command]
pub(crate) async fn restore() -> Result<(), String> { restore_config() }

pub(crate) fn restore_config() -> Result<(), String> {
    let _lock = CONSOLIDATION.lock().map_err(|error| error.to_string())?;
    let home = home()?;
    let file = consolidation_file(&home);
    let mut manifest = consolidation_manifest(&home)?;
    while let Some(backup) = manifest["backups"].as_array_mut().unwrap().pop() {
        let zip = home.join(backup["zip"].as_str().ok_or_else(|| crate::i18n::t("setup.error.backup-no-zip", &[]))?);
        let backup_dir = home.join(".frugal-deck").join("backups");
        if zip.parent() != Some(backup_dir.as_path()) || zip.extension().is_none_or(|ext| ext != "zip") {
            return Err(crate::i18n::t("setup.error.invalid-backup-path", &[("path", &zip.display())]));
        }
        safe_relative(&home, &zip)?;
        let mut caches = Vec::new();
        let mut command = Command::new(system32("tar.exe"));
        command.arg("-x").arg("-f").arg(&zip).arg("-C").arg(&home).creation_flags(NO_WINDOW);
        for change in backup["changes"].as_array().ok_or_else(|| crate::i18n::t("setup.error.backup-no-changes", &[]))? {
            for path in change["paths"].as_array().ok_or_else(|| crate::i18n::t("setup.error.backup-no-paths", &[]))? {
                let path = home.join(path.as_str().ok_or_else(|| crate::i18n::t("setup.error.expected-backup-path", &[]))?);
                let relative = safe_relative(&home, &path)?;
                if change["action"] == "keep" && change["account"] == "Claude Desktop" {
                    command.arg("--exclude").arg(relative.to_string_lossy().replace('\\', "/"));
                } else if let Some(store_path) = cache_in_store(&home, &path) {
                    caches.push((path, store_path));
                }
            }
        }
        let output = command.output().map_err(|error| path_error(&zip, error))?;
        if !output.status.success() { return Err(path_error(&zip, String::from_utf8_lossy(&output.stderr).trim())); }
        for (path, store_path) in caches {
            if !path.is_dir() && store_path.is_dir() { copy_directory(&home, &store_path, &path)?; }
        }
        if !manifest["backups"].as_array().unwrap().is_empty() { save_consolidation_json(&home, &file, &manifest)?; }
    }
    let mut errors = Vec::new();
    remove(&file, &mut errors);
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("deck-consolidation-{}-{stamp}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); }
    }

    #[test]
    fn temporary_clone_is_one_removable_cache_directory() {
        let temp = TempDir::new();
        let home = &temp.0;
        let dirs = [home.join(".claude-claude-5x")];
        let cache = plugin_cache(&dirs[0]);
        let clone = cache.join("temp_git_1796604142000_ii2gvc");
        let git = clone.join(".git");
        for name in ["hooks", "objects", "refs"] {
            fs::create_dir_all(git.join(name)).unwrap();
        }
        let version = cache.join("market").join("example").join("1.0");
        fs::create_dir_all(&version).unwrap();

        let mut copies: Vec<_> = cache_dirs(&dirs[0]).collect();
        copies.sort();
        assert_eq!(copies, [version, clone.clone()]);
        let edits = plan_consolidation(home, &dirs, "copy", clone.to_str().unwrap(), "remove").unwrap();
        validate_edits(home, &edits).unwrap();
        assert_eq!(edits[0].removals, [clone]);
        assert!(plan_consolidation(home, &dirs, "copy", git.join("hooks").to_str().unwrap(), "remove").is_err());
    }

    fn plugin_inventory(store: Option<&str>, account: &str) -> Value {
        plugin_row(store, account, true)
    }

    fn plugin_row(store: Option<&str>, account: &str, importable: bool) -> Value {
        let name = "example@market".to_owned();
        let stored = store.map(|version| {
            Places::from([(name.clone(), vec![json!({ "account": "Deck store", "scope": "user", "version": version })])])
        }).unwrap_or_default();
        let outside = Places::from([(name, vec![json!({ "account": "dev@example.com", "scope": "project", "version": account, "importable": importable })])]);
        group_inventory("plugin", &stored, &outside).remove(0)
    }

    #[test]
    fn in_store() {
        let row = plugin_inventory(Some("1.10.0"), "1.9");
        assert_eq!(row["status"], "in store");
        assert_eq!(row["action"], "remove");
        assert_eq!(row["store_version"], "1.10.0");
        assert_eq!(row["places"].as_array().unwrap().len(), 2);
        assert_eq!(plugin_inventory(Some("1.10.0"), "1.10")["status"], "in store");
    }

    #[test]
    fn newer_in_account() {
        assert!(newer_version("1.10", "1.9"));
        let row = plugin_inventory(Some("1.9"), "1.10");
        assert_eq!(row["status"], "newer in account");
        assert_eq!(row["action"], "import");
    }

    #[test]
    fn opaque_versions_are_not_newer() {
        let hash = "3c32168c6e4c";
        assert!(!newer_version("2.1.2", hash));
        assert!(!newer_version(hash, "2.1.2"));
        assert!(!newer_version("nightly", "release"));
        assert!(version_order("2.1.2", hash).is_eq());
        assert_eq!(stored_version(["1.0", hash, "2.0"].into_iter()), Some(hash));
        let row = plugin_inventory(Some(hash), "2.1.2");
        assert_eq!(row["store_version"], hash);
        assert_eq!(row["action"], "remove");
    }

    #[test]
    fn duplicate_plugins_are_removed_from_each_account() {
        let temp = TempDir::new();
        let home = &temp.0;
        let store = store_dir(home);
        let duplicate = "caveman@local-desktop-app-uploads";
        let same_id = "shopify-ai-toolkit@shopify";
        let account_version = "2.1.2";
        let store_version = "3c32168c6e4c";
        let store_cache = plugin_cache(&store).join("shopify").join("shopify-ai-toolkit").join(store_version);
        write_json(&store.join(INSTALLED_PLUGINS), &json!({"plugins": {
            "caveman@caveman": [{"version": "1.0", "installPath": store.join("caveman")}],
            (same_id): [{"version": store_version, "installPath": store_cache}],
        }})).unwrap();
        let dirs = [".claude", ".claude-claude-5x", ".claude-claude-sm"].map(|name| home.join(name));
        let (mut stored, mut outside) = (Places::new(), Places::new());
        plugin_places(&store, "Deck store", &mut stored);
        for dir in &dirs {
            let account_cache = plugin_cache(dir).join("shopify").join("shopify-ai-toolkit").join(account_version);
            fs::create_dir_all(&account_cache).unwrap();
            write_json(&dir.join(INSTALLED_PLUGINS), &json!({"plugins": {
                (duplicate): [{"version": "2.0", "installPath": dir.join("missing")}],
                (same_id): [{"version": account_version, "installPath": account_cache}],
            }})).unwrap();
            write_json(&dir.join("settings.json"), &json!({"enabledPlugins": {(duplicate): true, (same_id): true}})).unwrap();
            plugin_places(dir, dir.file_name().unwrap().to_str().unwrap(), &mut outside);
        }
        assert!(outside[duplicate].iter().all(|place| place["importable"] == false));
        assert!(outside[same_id].iter().all(|place| place["importable"] == true));
        let rows = group_inventory("plugin", &stored, &outside);
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["action"], "remove");
            let id = row["name"].as_str().unwrap();
            let edits = plan_consolidation(home, &dirs, "plugin", id, "remove").unwrap();
            validate_edits(home, &edits).unwrap();
            assert_eq!(edits.len(), dirs.len());
            for (edit, dir) in edits.iter().zip(&dirs) {
                let keep = if id == duplicate { same_id } else { duplicate };
                assert_eq!(edit.writes.len(), 2);
                assert_eq!(edit.writes[0].0, dir.join(INSTALLED_PLUGINS));
                assert!(edit.writes[0].1["plugins"].get(id).is_none());
                assert!(edit.writes[0].1["plugins"].get(keep).is_some());
                assert_eq!(edit.writes[1].0, dir.join("settings.json"));
                assert_eq!(edit.writes[1].1["enabledPlugins"], json!({(keep): true}));
            }
        }
        let edits = plan_plugin(home, &dirs, same_id, true).unwrap();
        assert!(edits[0].copies.is_empty());
        assert!(edits[0].writes.iter().all(|(path, _)| path != &store.join(INSTALLED_PLUGINS)));
    }

    #[test]
    fn store_paths_use_native_separators() {
        let temp = TempDir::new();
        let home = &temp.0;
        let store = store_dir(home);
        assert_eq!(store, home.join(".frugal-deck").join("store"));
        let installed = store.join(INSTALLED_PLUGINS);
        let known = store.join(KNOWN_MARKETPLACES);
        let cache = plugin_cache(&store).join("market").join("example").join("1.0");
        let location = store.join("plugins").join("marketplaces").join("market");
        write_json(&installed, &json!({"plugins": {"example@market": [{
            "installPath": store.join("plugins/cache/market/example/1.0"), "version": "1.0"
        }]}})).unwrap();
        write_json(&known, &json!({"market": {
            "installLocation": store.join("plugins/marketplaces/market"), "source": {"url": "https://example.test"}
        }})).unwrap();
        let edits = plan_store_paths(home).unwrap();
        validate_edits(home, &edits).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].writes, [
            (installed, json!({"plugins": {"example@market": [{"installPath": cache, "version": "1.0"}]}})),
            (known, json!({"market": {"installLocation": location, "source": {"url": "https://example.test"}}})),
        ]);
        for (path, config) in &edits[0].writes { write_json(path, config).unwrap(); }
        assert!(plan_store_paths(home).unwrap().is_empty());
    }

    #[test]
    fn not_in_store() {
        let row = plugin_inventory(None, "2");
        assert_eq!(row["status"], "not in store");
        assert_eq!(row["action"], "import");
        assert!(row["store_version"].is_null());
        let row = plugin_row(None, "2", false);
        assert_eq!(row["status"], "can't import");
        assert_eq!(row["action"], "keep");
        assert_eq!(plugin_row(Some("1"), "2", false)["status"], "in store");
    }

    #[test]
    fn desktop_only() {
        let mut places = Places::new();
        mcp_places(&json!({ "example": { "type": "http", "url": "https://example.test",
            "headers": { "Authorization": "secret" }, "env": { "API_KEY": "secret" } } }),
            Path::new("Claude"), "Claude Desktop", "desktop", None, &mut places);
        let row = group_inventory("mcp", &Places::new(), &places).remove(0);
        assert_eq!(row["status"], "not in store");
        assert_eq!(row["action"], "keep");
        assert_eq!(row["places"][0]["detail"], json!({ "type": "http", "url": "https://example.test" }));
    }
}
