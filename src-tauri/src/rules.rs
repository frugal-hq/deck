// Rules a chat changes for itself: the MCP servers and plugins it adds or turns off against its group's, workspace's and All chats' rules.
// The diff belongs to the chat's handoff chain and is keyed by the chain's root, the index's chatId, so every session of the chain launches with it.
// Settings: rulesRoots [session id], sessions that start a fresh rules chain though they stay linked to their parent; chainRules { root: { mcpOn, mcpOff, pluginsOn, pluginsOff } }, each a list of names or plugin ids.
use serde_json::{json, Value};
use std::sync::Mutex;
use tauri::State;
use crate::accounts::{array, is_frugal, mcp_entry, Accounts};
use crate::index::Index;

type Result<T> = std::result::Result<T, String>;
const FIELDS: [&str; 4] = ["mcpOn", "mcpOff", "pluginsOn", "pluginsOff"];
const FRUGAL: &str = "frugal@frugal";

fn names(diff: &Value, field: &str) -> Vec<String> {
    array(&diff[field]).iter().filter_map(Value::as_str).map(str::to_owned).collect()
}

// The saved diff of a chain, with every list present.
pub fn chain_diff(settings: &Value, root: &str) -> Value {
    let saved = &settings["chainRules"][root];
    json!(FIELDS.iter().map(|field| (field.to_string(), json!(names(saved, field)))).collect::<serde_json::Map<_, _>>())
}

// A session's rules chain: walk its parents up to the first rules root or the chat's first session; one the index does not know yet starts its own.
pub fn chain_root(index: &Index, settings: &Value, id: &str) -> String {
    walk_root(settings, id, |id| index.session(id).and_then(|session| session["parentId"].as_str().map(str::to_owned)))
}

fn walk_root(settings: &Value, id: &str, parent: impl Fn(&str) -> Option<String>) -> String {
    let roots = array(&settings["rulesRoots"]);
    let mut seen = vec![id.to_owned()];
    let mut at = id.to_owned();
    while !roots.contains(&json!(at)) {
        match parent(&at).filter(|p| !seen.contains(p)) {
            Some(next) => { seen.push(next.clone()); at = next; }
            None => break,
        }
    }
    at
}

// The chat's allowed and denied servers and its Deck --mcp-config with the diff on top: an added server loads, a turned-off one does not.
#[allow(clippy::too_many_arguments)]
pub fn apply_mcp(settings: &Value, store: &Value, own: &Value, account_id: &str, diff: &Value, delegate_only: &[Value], allowed: &mut Vec<Value>, denied: &mut Vec<Value>, config: &mut Option<Value>) {
    let entries = |name: &str| {
        let mut entries = array(&settings["mcpTargets"][name]).to_vec();
        let entry = store.get(name).and_then(|server| mcp_entry(server["type"].as_str().unwrap_or(if server.get("command").is_some() { "stdio" } else { "" }), server));
        if let Some(entry) = entry.filter(|entry| !entries.contains(entry)) { entries.push(entry); }
        if entries.is_empty() { entries.push(json!({"serverName": name})); }
        entries
    };
    let off = names(diff, "mcpOff");
    for name in names(diff, "mcpOn").iter().filter(|name| !is_frugal(name) && !off.contains(name)) {
        let blocked = array(&settings["mcpAccountsOff"][name.as_str()]).contains(&json!(account_id));
        if blocked || delegate_only.contains(&json!(name)) { continue; }
        let wanted = entries(name);
        denied.retain(|entry| !wanted.contains(entry) && *entry != json!({"serverName": name}));
        for entry in wanted { if !allowed.contains(&entry) { allowed.push(entry); } }
        if let Some(server) = store.get(name).filter(|_| own["mcpServers"].get(name).is_none()) {
            config.get_or_insert_with(|| json!({"mcpServers": {}}))["mcpServers"][name.as_str()] = server.clone();
        }
    }
    for name in off.iter().filter(|name| !is_frugal(name)) {
        let unwanted = entries(name);
        allowed.retain(|entry| !unwanted.contains(entry));
        for entry in std::iter::once(json!({"serverName": name})).chain(unwanted) { if !denied.contains(&entry) { denied.push(entry); } }
        if let Some(servers) = config.as_mut().and_then(|config| config["mcpServers"].as_object_mut()) { servers.remove(name); }
    }
    if config.as_ref().is_some_and(|config| config["mcpServers"].as_object().is_some_and(|servers| servers.is_empty())) { *config = None; }
}

// Plugin states with the diff on top: an added plugin loses its off state, a turned-off one gets it.
pub fn apply_plugins(mut states: Value, diff: &Value) -> Value {
    if let Some(map) = states.as_object_mut() {
        for id in names(diff, "pluginsOn") { map.remove(&id); }
        for id in names(diff, "pluginsOff").into_iter().filter(|id| id != FRUGAL) { map.insert(id, json!("off")); }
    }
    states
}

fn valid_root(root: &str) -> bool {
    !root.is_empty() && root.len() <= 100 && root.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[tauri::command]
pub fn chain_rules_set(accounts: State<'_, Mutex<Accounts>>, root: String, diff: Value) -> Result<()> {
    let list = |field: &str| -> Option<Vec<Value>> {
        let ids = diff[field].as_array().filter(|ids| ids.len() <= 200)?;
        let ok = ids.iter().all(|id| id.as_str().is_some_and(|id| !id.is_empty() && id.encode_utf16().count() <= 200 && (field.starts_with("mcp") || (id != FRUGAL && crate::plugins::valid_id(id)))));
        ok.then(|| ids.clone())
    };
    let lists: Option<Vec<_>> = FIELDS.iter().map(|field| list(field).map(|ids| (*field, ids))).collect();
    let (true, Some(lists)) = (valid_root(&root), lists) else { return Err(crate::i18n::t("error.invalid-list", &[]).into()) };
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    let rules = crate::accounts::object(crate::accounts::object(&mut settings).entry("chainRules").or_insert_with(|| json!({})));
    let saved: serde_json::Map<_, _> = lists.into_iter().filter(|(_, ids)| !ids.is_empty()).map(|(field, ids)| (field.to_owned(), json!(ids))).collect();
    if saved.is_empty() { rules.remove(&root); } else { rules.insert(root, Value::Object(saved)); }
    accounts.save(&settings).map_err(|e| e.to_string())
}

// Marks a session as the start of a fresh rules chain once its id is known; its parent link stays.
#[tauri::command]
pub fn chain_rules_root(accounts: State<'_, Mutex<Accounts>>, id: String) -> Result<()> {
    if !valid_root(&id) { return Err(crate::i18n::t("error.invalid-list", &[]).into()); }
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    let roots = crate::accounts::object(&mut settings).entry("rulesRoots").or_insert_with(|| json!([]));
    let Some(roots) = roots.as_array_mut() else { return Err(crate::i18n::t("error.invalid-list", &[]).into()) };
    if roots.contains(&json!(id)) { return Ok(()); }
    roots.push(json!(id));
    accounts.save(&settings).map_err(|e| e.to_string())
}

// The sessions that start a fresh rules chain.
#[tauri::command]
pub fn chain_rules_roots(accounts: State<'_, Mutex<Accounts>>) -> Value {
    json!(array(&accounts.lock().unwrap().load()["rulesRoots"]))
}

// Every chain with rules of its own, for Settings > Extensions.
#[tauri::command]
pub fn chain_rules_list(accounts: State<'_, Mutex<Accounts>>) -> Value {
    let settings = accounts.lock().unwrap().load();
    json!(settings["chainRules"].as_object().into_iter().flatten().map(|(root, _)| json!({ "root": root, "diff": chain_diff(&settings, root) })).collect::<Vec<_>>())
}

// What a chat's popover draws: its chain, the chain's diff, and the rules it inherits as lists (the global servers, each scope's on and off lists, the plugins turned off).
// id is the session whose chat places it: for a handoff not indexed yet, the session it came from.
#[tauri::command]
pub fn chat_rules(accounts: State<'_, Mutex<Accounts>>, index: State<'_, Index>, id: String, folder: String, group: Value, space: Value) -> Value {
    let (chat_topic, saved) = index.chat_place(&id);
    let space = if saved.is_null() { space } else { saved };
    let topic = group.as_str().filter(|group| !group.is_empty()).map(str::to_owned).or(chat_topic);
    let workspaces = index.workspaces_of(&space, topic.as_deref(), &folder);
    let accounts = accounts.lock().unwrap();
    let settings = accounts.load();
    let mut scopes = vec![json!({"folder": folder})];
    scopes.extend(topic.iter().map(|topic| json!({"group": topic})));
    scopes.extend(workspaces.iter().map(|workspace| json!({"workspace": workspace})));
    let lists = |scope: &Value| json!({ "on": accounts.mcp_on(scope).unwrap_or_else(|_| json!([])), "off": accounts.mcp_off(scope).unwrap_or_else(|_| json!([])) });
    let states = crate::plugins::scoped_states(&settings, topic.as_deref(), &workspaces);
    let plugins_off: Vec<_> = states.as_object().into_iter().flatten().filter(|(_, state)| *state == "off").map(|(id, _)| id.clone()).collect();
    json!({
        "root": chain_root(&index, &settings, &id),
        "diff": chain_diff(&settings, &chain_root(&index, &settings, &id)),
        "group": topic,
        "workspace": workspaces.first(),
        "mcp": { "global": accounts.mcp_global(), "scopes": scopes.iter().map(lists).collect::<Vec<_>>() },
        "pluginsOff": plugins_off,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lists_are_always_present() {
        let settings = json!({"chainRules": {"root": {"mcpOn": ["linear"], "pluginsOff": ["a@m"]}}});
        assert_eq!(chain_diff(&settings, "root"), json!({"mcpOn": ["linear"], "mcpOff": [], "pluginsOn": [], "pluginsOff": ["a@m"]}));
        assert_eq!(chain_diff(&settings, "other"), json!({"mcpOn": [], "mcpOff": [], "pluginsOn": [], "pluginsOff": []}));
    }

    #[test]
    fn mcp_diff_adds_over_a_scope_off_and_turns_off_a_loaded_server() {
        let settings = json!({"mcpTargets": {"github": [{"serverUrl": "https://github.test/mcp"}]}, "mcpAccountsOff": {"blocked": ["side"]}});
        let store = json!({"linear": {"type": "http", "url": "https://linear.test/mcp"}, "blocked": {"command": "b"}});
        let diff = json!({"mcpOn": ["linear", "blocked", "plugin:frugal:accounts"], "mcpOff": ["github"]});
        let linear = json!({"serverUrl": "https://linear.test/mcp"});
        let github = json!({"serverUrl": "https://github.test/mcp"});
        let run = |account: &str, own: Value| {
            let (mut allowed, mut denied, mut config) = (vec![github.clone()], vec![json!({"serverName": "linear"}), linear.clone()], None);
            apply_mcp(&settings, &store, &own, account, &diff, &[], &mut allowed, &mut denied, &mut config);
            (allowed, denied, config)
        };
        let (allowed, denied, config) = run("main", json!({}));
        assert_eq!(allowed, [linear.clone(), json!({"serverCommand": ["b"]})]);
        assert_eq!(denied, [json!({"serverName": "github"}), github.clone()]);
        assert_eq!(config.unwrap()["mcpServers"], json!({"linear": store["linear"], "blocked": store["blocked"]}));
        // An account that blocks a server keeps it out, and a native copy keeps its own config.
        let (allowed, _, config) = run("side", json!({"mcpServers": {"linear": {}}}));
        assert_eq!(allowed, [linear]);
        assert!(config.is_none());
        // Turning off the only Deck server leaves no --mcp-config.
        let (mut allowed, mut denied, mut config) = (vec![], vec![], Some(json!({"mcpServers": {"linear": store["linear"]}})));
        apply_mcp(&settings, &store, &json!({}), "main", &json!({"mcpOff": ["linear"]}), &[], &mut allowed, &mut denied, &mut config);
        assert!(config.is_none() && allowed.is_empty() && denied.contains(&json!({"serverName": "linear"})));
    }

    #[test]
    fn plugin_diff_clears_or_sets_the_off_state() {
        let states = json!({"a@m": "off", "b@m": "auto"});
        let diff = json!({"pluginsOn": ["a@m"], "pluginsOff": ["c@m", "b@m", FRUGAL]});
        assert_eq!(apply_plugins(states, &diff), json!({"b@m": "off", "c@m": "off"}));
    }

    #[test]
    fn a_rules_root_stops_the_walk_and_a_handoff_inherits() {
        let parents = |id: &str| match id { "c" => Some("b".to_owned()), "b" => Some("a".to_owned()), _ => None };
        assert_eq!(walk_root(&json!({}), "c", parents), "a");
        assert_eq!(walk_root(&json!({"rulesRoots": ["b"]}), "c", parents), "b");
        assert_eq!(walk_root(&json!({"rulesRoots": ["b"]}), "b", parents), "b");
        assert_eq!(walk_root(&json!({"rulesRoots": ["b"]}), "a", parents), "a");
        assert_eq!(walk_root(&json!({}), "new", parents), "new");
    }

    #[test]
    fn roots_are_session_ids() {
        assert!(valid_root("3f2c9a1e-0000-4000-8000-000000000000"));
        assert!(!valid_root("") && !valid_root("../x") && !valid_root(&"a".repeat(101)));
    }
}
