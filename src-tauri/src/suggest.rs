// Suggestions that need no model: keyword matching over catalogs, the stack of a folder, the limits for a PC and the MCP registry's replies.
// Nothing here spends tokens; the callers decide where the text comes from.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use crate::procs::{Budget, BALANCED, LIGHT, PERFORMANCE};

// Words that say nothing about a plugin or a project, in the form `stem` leaves them.
const STOP: &[&str] = &[
    "a", "an", "and", "or", "the", "to", "for", "of", "in", "on", "with", "my", "me", "it", "is", "be", "do", "that", "this", "use", "used", "using",
    "want", "need", "help", "please", "can", "how", "from", "by", "at", "as", "into", "all", "new", "get", "make", "work", "some", "you", "your",
    "our", "we", "are", "was", "will", "should", "would", "so", "if", "not", "no", "but", "also", "any", "each", "via", "its", "have", "has",
    "plugin", "mcp", "server", "tool", "claude", "code", "ai", "agent", "official", "local", "remote",
];

// Plurals only: ies, sses and a trailing s, so "pull requests" and "pull request" meet.
fn stem(word: &str) -> String {
    if word.len() > 4 && word.ends_with("ies") { return format!("{}y", &word[..word.len() - 3]); }
    if word.len() > 4 && word.ends_with("sses") { return word[..word.len() - 2].to_owned(); }
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") && !word.ends_with("us") && !word.ends_with("is") { return word[..word.len() - 1].to_owned(); }
    word.to_owned()
}

// Lowercase stems in the order they first appear, without stop words.
pub fn term_list(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|word| word.chars().count() >= 2)
        .map(stem).filter(|word| !STOP.contains(&word.as_str()) && seen.insert(word.clone())).collect()
}

pub fn terms(text: &str) -> BTreeSet<String> { term_list(text).into_iter().collect() }

pub struct Entry {
    pub id: String,
    pub name: String,
    pub tags: Vec<String>,
    pub description: String,
}

pub struct Hit {
    pub id: String,
    pub score: u32,
    pub terms: Vec<String>,
}

// A term in the name or a tag counts 3, one in the description 1. Entries under `min` are left out; best first, then by id.
pub fn rank(entries: &[Entry], query: &BTreeSet<String>, min: u32) -> Vec<Hit> {
    let mut hits: Vec<Hit> = entries.iter().filter_map(|entry| {
        let strong = terms(&format!("{} {}", entry.name, entry.tags.join(" ")));
        let weak = terms(&entry.description);
        let mut hit = Hit { id: entry.id.clone(), score: 0, terms: Vec::new() };
        for term in query {
            let points = if strong.contains(term) { 3 } else if weak.contains(term) { 1 } else { continue };
            hit.score += points;
            hit.terms.push(term.clone());
        }
        (hit.score > 0 && hit.score >= min).then_some(hit)
    }).collect();
    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    hits
}

// File name (lowercase) to what it says about the project.
const MARKERS: &[(&str, &[&str])] = &[
    ("package.json", &["node", "npm", "javascript"]), ("tsconfig.json", &["typescript"]), ("cargo.toml", &["rust", "cargo"]),
    ("pyproject.toml", &["python"]), ("requirements.txt", &["python", "pip"]), ("setup.py", &["python"]), ("pipfile", &["python"]),
    ("go.mod", &["go", "golang"]), ("pom.xml", &["java", "maven"]), ("build.gradle", &["java", "gradle"]), ("build.gradle.kts", &["kotlin", "java", "gradle"]),
    ("dockerfile", &["docker", "container"]), ("docker-compose.yml", &["docker", "container"]), ("compose.yaml", &["docker", "container"]),
    ("plugin.yml", &["minecraft", "bukkit", "spigot", "paper"]), ("paper-plugin.yml", &["minecraft", "paper"]),
    ("gemfile", &["ruby"]), ("composer.json", &["php"]), ("pubspec.yaml", &["dart", "flutter"]), ("package.swift", &["swift"]),
    ("cmakelists.txt", &["cpp", "cmake"]), (".gitlab-ci.yml", &["gitlab", "ci"]), ("main.tf", &["terraform"]),
];
const EXTENSIONS: &[(&str, &[&str])] = &[(".csproj", &["dotnet", "csharp"]), (".sln", &["dotnet", "csharp"]), (".tf", &["terraform"])];
// Manifests whose dependencies say more: a name that appears in one adds its words.
const MANIFESTS: &[&str] = &["package.json", "cargo.toml", "pyproject.toml", "requirements.txt", "go.mod", "pom.xml", "build.gradle", "build.gradle.kts", "composer.json", "gemfile", "pubspec.yaml"];
const DEPENDENCIES: &[(&str, &[&str])] = &[
    ("react", &["react"]), ("vue", &["vue"]), ("svelte", &["svelte"]), ("angular", &["angular"]), ("next", &["next", "react"]), ("nuxt", &["nuxt", "vue"]),
    ("express", &["express"]), ("electron", &["electron"]), ("tauri", &["tauri"]), ("playwright", &["playwright"]), ("puppeteer", &["puppeteer"]),
    ("selenium", &["selenium"]), ("jest", &["jest"]), ("vitest", &["vitest"]), ("pytest", &["pytest"]), ("tailwindcss", &["tailwind", "css"]),
    ("prisma", &["prisma", "database"]), ("pg", &["postgres", "database"]), ("postgres", &["postgres", "database"]), ("psycopg2", &["postgres", "database"]),
    ("asyncpg", &["postgres", "database"]), ("sqlx", &["sql", "database"]), ("sqlite", &["sqlite", "database"]), ("rusqlite", &["sqlite", "database"]),
    ("mysql", &["mysql", "database"]), ("mongodb", &["mongodb", "database"]), ("mongoose", &["mongodb", "database"]), ("redis", &["redis"]),
    ("stripe", &["stripe"]), ("firebase", &["firebase"]), ("supabase", &["supabase"]), ("graphql", &["graphql"]), ("django", &["django"]),
    ("flask", &["flask"]), ("fastapi", &["fastapi"]), ("pandas", &["pandas", "data"]), ("numpy", &["numpy", "data"]), ("torch", &["pytorch"]),
    ("tensorflow", &["tensorflow"]), ("openai", &["openai"]), ("anthropic", &["anthropic"]), ("sentry", &["sentry"]), ("kubernetes", &["kubernetes"]),
];
const SKIP: &[&str] = &["node_modules", "target", "vendor", "dist", "build", "out"];

fn add(found: &mut BTreeSet<String>, words: &[&str]) { found.extend(terms(&words.join(" "))); }

fn dependencies(path: &Path, found: &mut BTreeSet<String>) {
    let mut text = String::new();
    // A manifest over 1 MB is a lock file or generated; the first MB still names the dependencies.
    if fs::File::open(path).and_then(|file| file.take(1 << 20).read_to_string(&mut text)).is_err() { return; }
    let words = terms(&text);
    for (name, adds) in DEPENDENCIES {
        if words.contains(&stem(name)) { add(found, adds); }
    }
}

// The folder and its direct subfolders (a monorepo keeps src-tauri/Cargo.toml one level down); never node_modules, target and the like.
fn scan(folder: &Path, depth: u32, found: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    let mut subfolders = Vec::new();
    for entry in entries.flatten().take(500) {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if name == ".github" && fs::read_dir(path.join("workflows")).is_ok_and(|mut files| files.next().is_some()) { add(found, &["github", "actions", "ci"]); }
            if depth == 0 && !name.starts_with('.') && !SKIP.contains(&name.as_str()) { subfolders.push(path); }
            continue;
        }
        if let Some((_, words)) = MARKERS.iter().find(|(file, _)| *file == name).or_else(|| EXTENSIONS.iter().find(|(extension, _)| name.ends_with(*extension))) { add(found, words); }
        if MANIFESTS.contains(&name.as_str()) || name.ends_with(".csproj") { dependencies(&path, found); }
    }
    // Maven and Gradle projects keep a Minecraft plugin's descriptor under src/main/resources.
    for file in ["plugin.yml", "paper-plugin.yml"] {
        if folder.join("src/main/resources").join(file).is_file() { add(found, &["minecraft", "paper"]); }
    }
    subfolders.sort();
    for subfolder in subfolders.into_iter().take(40) { scan(&subfolder, 1, found); }
}

// The words that describe a folder's stack, from its files; match them with `rank`.
pub fn detect_stack(folder: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    scan(folder, 0, &mut found);
    found
}

fn registry_remote(server: &Value) -> Option<(&'static str, String)> {
    server["remotes"].as_array()?.iter().find_map(|remote| {
        let url = remote["url"].as_str().filter(|url| url.starts_with("https://") && !url.contains('{'))?;
        match remote["type"].as_str()? { "streamable-http" => Some(("http", url.to_owned())), "sse" => Some(("sse", url.to_owned())), _ => None }
    })
}

// The identifier ends up in a command line the person reads before adding it; a flag or a shell word never gets through.
fn safe_identifier(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.starts_with('-') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '/' | '.' | '_' | '-'))
}

fn registry_package(server: &Value) -> Option<String> {
    server["packages"].as_array()?.iter().find_map(|package| {
        let id = package["identifier"].as_str().filter(|id| safe_identifier(id))?;
        if package["transport"]["type"].as_str().is_some_and(|kind| kind != "stdio") { return None; }
        match package["registryType"].as_str()? { "npm" => Some(format!("npx -y {id}")), "pypi" => Some(format!("uvx {id}")), _ => None }
    })
}

// A server name in the registry is reverse DNS, namespace/name; the form takes letters, digits, - and _.
fn registry_name(name: &str) -> String {
    name.rsplit('/').next().unwrap_or_default().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(64).collect()
}

// The best server of a registry listing (`servers` of GET /v0.1/servers) for the words of a request, as the Add form takes it:
// {name, transport, target, note}. A server needs a name that matches and a remote or a package that can run.
pub fn registry_server(servers: &[Value], query: &[String]) -> Option<Value> {
    let mut best: Option<(u32, usize, Value)> = None;
    for item in servers {
        let server = item.get("server").unwrap_or(item);
        let full = server["name"].as_str().unwrap_or_default();
        let name = registry_name(full);
        let (transport, target) = match (registry_remote(server), registry_package(server)) {
            (Some((transport, url)), _) => (transport, url),
            (None, Some(command)) => ("stdio", command),
            _ => continue,
        };
        if name.is_empty() { continue; }
        let strong = terms(&name);
        let weak = terms(&format!("{} {}", full.rsplit_once('/').map_or("", |(namespace, _)| namespace), server["description"].as_str().unwrap_or_default()));
        let score: u32 = query.iter().map(|term| if strong.contains(term) { 3 } else if weak.contains(term) { 1 } else { 0 }).sum();
        // Without a hit on the name itself, a registry search that matched a namespace is not the server asked for.
        if !query.iter().any(|term| strong.contains(term)) { continue; }
        if best.as_ref().is_none_or(|(top, length, _)| score > *top || (score == *top && name.len() < *length)) {
            let needs: Vec<&str> = server["packages"].as_array().into_iter().flatten().flat_map(|package| package["environmentVariables"].as_array().into_iter().flatten())
                .filter(|variable| variable["isRequired"] == true).filter_map(|variable| variable["name"].as_str()).collect();
            let mut note = server["description"].as_str().unwrap_or_default().trim().to_owned();
            if transport == "stdio" && !needs.is_empty() { note = format!("{note} {}", crate::i18n::t("mcp.add.needs", &[("names", &needs.join(", "))])).trim().to_owned(); }
            let length = name.len();
            best = Some((score, length, json!({ "name": name, "transport": transport, "target": target, "note": note })));
        }
    }
    best.map(|(_, _, server)| server)
}

const GIB: f64 = 1_073_741_824.0;

// Limits for a PC from its cores, RAM, video memory and free disk: a preset by size, then the numbers the machine's weak spots change.
// The same shape the Performance settings take: {mode, custom, reason}; mode is custom when a number moved off its preset.
pub fn perf_rules(profile: &Value) -> Value {
    let cores = profile["cores"].as_u64().unwrap_or(0);
    let ram = profile["ram_bytes"].as_u64().unwrap_or(0) as f64 / GIB;
    let vram = profile["gpus"].as_array().into_iter().flatten().filter_map(|gpu| gpu["vram_bytes"].as_u64()).max().map(|bytes| bytes as f64 / GIB);
    let free = profile["disk_free_bytes"].as_u64().filter(|&bytes| bytes > 0).map(|bytes| bytes as f64 / GIB);
    // A size left at 0 is unknown, not small.
    let (mode, preset) = if (cores > 0 && cores <= 4) || (ram > 0.0 && ram < 8.0) { ("light", LIGHT) } else if cores >= 12 && ram >= 32.0 { ("performance", PERFORMANCE) } else { ("balanced", BALANCED) };
    let (threads, memory) = (cores.to_string(), format!("{ram:.0}"));
    let mut reason = crate::i18n::t(&format!("settings.performance.suggest.reason.{mode}"), &[("cores", &threads), ("ram", &memory)]);
    let mut budget: Budget = preset;
    if let Some(vram) = vram.filter(|vram| *vram < 4.0 && budget.gpu > 20) {
        budget.gpu = 20;
        reason = format!("{reason} {}", crate::i18n::t("settings.performance.suggest.reason.vram", &[("vram", &format!("{vram:.0}"))]));
    }
    if let Some(free) = free.filter(|free| *free < 20.0 && (budget.parallel == 0 || budget.parallel > 2)) {
        budget.parallel = 2;
        reason = format!("{reason} {}", crate::i18n::t("settings.performance.suggest.reason.disk", &[("free", &format!("{free:.0}"))]));
    }
    json!({ "mode": if budget == preset { mode } else { "custom" }, "custom": budget, "reason": reason })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!("frugal-suggest-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }
    impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn entry(id: &str, tags: &[&str], description: &str) -> Entry {
        Entry { id: id.into(), name: id.split('@').next().unwrap().into(), tags: tags.iter().map(|tag| (*tag).into()).collect(), description: description.into() }
    }

    fn ids(hits: &[Hit]) -> Vec<&str> { hits.iter().map(|hit| hit.id.as_str()).collect() }

    #[test]
    fn terms_lowercase_stem_plurals_and_drop_stop_words() {
        assert_eq!(term_list("Review the Pull Requests, and Queries"), ["review", "pull", "request", "query"]);
        assert_eq!(terms("classes class glass bus"), BTreeSet::from(["bus", "class", "glass"].map(String::from)));
        assert_eq!(terms("A, I and the"), BTreeSet::new());
    }

    #[test]
    fn rank_weighs_name_and_tags_over_description() {
        let entries = [entry("figma@m", &["design"], "Read Figma files"), entry("review-bot@m", &["github"], "Review pull requests"), entry("other@m", &[], "Pull things")];
        let hits = rank(&entries, &terms("review pull requests, work with Figma"), 1);
        assert_eq!(ids(&hits), ["review-bot@m", "figma@m", "other@m"]);
        assert_eq!(hits[0].terms, ["pull", "request", "review"]);
        assert_eq!(ids(&rank(&entries, &terms("pull requests"), 3)), Vec::<&str>::new());
        assert_eq!(ids(&rank(&entries, &terms("FIGMA files"), 1)), ["figma@m"]);
        assert!(rank(&entries, &terms("kubernetes"), 1).is_empty());
        assert!(rank(&entries, &BTreeSet::new(), 0).is_empty());
    }

    #[test]
    fn detect_stack_reads_manifests_and_markers() {
        let rust = TempDir::new();
        rust.file("src-tauri/Cargo.toml", "[dependencies]\ntauri = \"2\"\nsqlx = \"0.8\"\n");
        rust.file("package.json", r#"{"dependencies": {"react": "^19", "@playwright/test": "1"}}"#);
        rust.file(".github/workflows/ci.yml", "on: push");
        rust.file("node_modules/left-pad/package.json", r#"{"name": "django"}"#);
        let stack = detect_stack(&rust.0);
        for word in ["rust", "cargo", "tauri", "sql", "database", "node", "react", "playwright", "github", "action", "ci"] { assert!(stack.contains(word), "{word} in {stack:?}"); }
        for word in ["django", "minecraft", "docker"] { assert!(!stack.contains(word), "{word} in {stack:?}"); }

        let other = TempDir::new();
        other.file("src/main/resources/plugin.yml", "name: Demo");
        other.file("pom.xml", "<project/>");
        other.file("Dockerfile", "FROM scratch");
        other.file("App.csproj", "<Project/>");
        other.file("requirements.txt", "Django==5\npandas\n");
        let stack = detect_stack(&other.0);
        for word in ["minecraft", "paper", "java", "maven", "docker", "dotnet", "csharp", "python", "django", "panda", "data"] { assert!(stack.contains(word), "{word} in {stack:?}"); }
        assert!(detect_stack(&other.0.join("missing")).is_empty());
        assert!(detect_stack(&TempDir::new().0).is_empty());
    }

    #[test]
    fn stack_and_notes_map_to_catalog_entries() {
        let project = TempDir::new();
        project.file("Cargo.toml", "[dependencies]\nserde = 1\n");
        project.file("plugin.yml", "main: a.B");
        let entries = [entry("rust-analyzer-lsp@m", &["lsp"], "Rust language server"), entry("paper-tools@m", &["minecraft"], "Plugins for servers"), entry("viewer@m", &[], "Open Figma files"), entry("go-lsp@m", &["go"], "Go language server")];
        let mut signals = detect_stack(&project.0);
        signals.extend(terms("Notes: we also open Figma designs"));
        assert_eq!(ids(&rank(&entries, &signals, 3)), ["paper-tools@m", "rust-analyzer-lsp@m"]);
        assert_eq!(ids(&rank(&entries, &signals, 1)), ["paper-tools@m", "rust-analyzer-lsp@m", "viewer@m"]);
    }

    #[test]
    fn registry_server_picks_a_named_match_that_can_run() {
        let servers: Vec<Value> = serde_json::from_str(r##"[
            {"server": {"name": "io.github.someone/github-huggingface-search", "description": "Trending repos", "remotes": [{"type": "streamable-http", "url": "https://example.com/mcp"}]}},
            {"server": {"name": "io.github.github/github-mcp-server", "description": "GitHub's official server", "remotes": [{"type": "streamable-http", "url": "https://api.example.com/mcp/"}]}},
            {"server": {"name": "io.github.someone/github-templated", "remotes": [{"type": "streamable-http", "url": "https://{tenant}.example.com/mcp"}]}},
            {"server": {"name": "com.acme/postgres", "description": "Postgres access", "packages": [{"registryType": "npm", "identifier": "@acme/postgres-mcp", "transport": {"type": "stdio"}, "environmentVariables": [{"name": "DATABASE_URL", "isRequired": true}, {"name": "LOG", "isRequired": false}]}]}},
            {"server": {"name": "com.acme/postgres-pip", "description": "Postgres", "packages": [{"registryType": "pypi", "identifier": "--evil", "transport": {"type": "stdio"}}]}},
            {"server": {"name": "com.acme/postgres-docker", "description": "Postgres", "packages": [{"registryType": "oci", "identifier": "acme/pg", "transport": {"type": "stdio"}}]}}
        ]"##).unwrap();
        let query = |text: &str| term_list(text);
        let github = registry_server(&servers, &query("GitHub's official server")).unwrap();
        assert_eq!((github["name"].as_str(), github["transport"].as_str(), github["target"].as_str()), (Some("github-mcp-server"), Some("http"), Some("https://api.example.com/mcp/")));
        assert_eq!(github["note"], "GitHub's official server");
        let postgres = registry_server(&servers, &query("a local Postgres")).unwrap();
        assert_eq!((postgres["name"].as_str(), postgres["transport"].as_str(), postgres["target"].as_str()), (Some("postgres"), Some("stdio"), Some("npx -y @acme/postgres-mcp")));
        assert!(postgres["note"].as_str().unwrap().starts_with("Postgres access"), "{postgres}");
        assert!(postgres["note"].as_str().unwrap().contains("DATABASE_URL") && !postgres["note"].as_str().unwrap().contains("LOG"));
        assert!(registry_server(&servers, &query("kubernetes")).is_none());
        assert!(registry_server(&servers[4..], &query("postgres")).is_none());
        assert!(registry_server(&[], &query("github")).is_none());
        assert_eq!(registry_name("com.acme/My Server!"), "My-Server");
    }

    fn profile(cores: u64, ram: u64, vram: Option<u64>, free: Option<u64>) -> Value {
        json!({ "cores": cores, "ram_bytes": ram << 30, "gpus": vram.map(|vram| json!({ "name": "GPU", "vram_bytes": vram << 30 })).into_iter().collect::<Vec<_>>(), "disk_free_bytes": free.map(|free| free << 30) })
    }

    #[test]
    fn perf_rules_pick_a_preset_by_size_then_adjust() {
        let budget = |suggestion: &Value| ["cpu", "ram", "gpu", "parallel"].map(|key| suggestion["custom"][key].as_i64().unwrap());
        let cases = [
            (profile(4, 32, None, None), "light", [10, 10, 0, 1]),
            (profile(16, 6, None, None), "light", [10, 10, 0, 1]),
            (profile(8, 16, Some(8), Some(500)), "balanced", [40, 40, 30, 3]),
            (profile(16, 64, Some(12), Some(500)), "performance", [90, 85, 90, 0]),
            (profile(16, 64, Some(2), Some(500)), "custom", [90, 85, 20, 0]),
            (profile(16, 64, Some(12), Some(10)), "custom", [90, 85, 90, 2]),
            (profile(8, 16, None, Some(10)), "custom", [40, 40, 30, 2]),
            (profile(8, 16, Some(2), Some(10)), "custom", [40, 40, 20, 2]),
            (json!({ "cores": 8, "ram_bytes": 0, "gpus": [] }), "balanced", [40, 40, 30, 3]),
        ];
        for (input, mode, numbers) in cases {
            let suggestion = perf_rules(&input);
            assert_eq!((suggestion["mode"].as_str().unwrap(), budget(&suggestion)), (mode, numbers), "{input}");
            assert!(!suggestion["reason"].as_str().unwrap().trim().is_empty());
        }
        assert!(perf_rules(&profile(16, 64, Some(2), Some(10)))["reason"].as_str().unwrap().contains("10"));
        assert!(perf_rules(&json!({}))["custom"]["cpu"].is_number());
    }
}
