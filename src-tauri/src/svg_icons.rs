// Generated sidebar icons: an SVG sanitizer (the trust boundary between model output and the UI) and the saved library in
// ~/.frugal-deck/icons (<sha256>.svg files plus index.json with the name each was generated for and when).

use crate::accounts::{read_json, write_json, Accounts};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

pub const MAX_BYTES: usize = 8 * 1024;
const MAX_ELEMENTS: usize = 64;
const MAX_DEPTH: usize = 8;
const NAME_UTF16: usize = 500;
static LIBRARY: Mutex<()> = Mutex::new(());

const ELEMENTS: &[&str] = &[
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon", "defs", "linearGradient", "radialGradient", "stop",
];

#[derive(Clone, Copy)]
enum Kind { Number, Path, Points, Transform, ViewBox, Paint, Id, Words(&'static [&'static str]) }

fn attribute(name: &str) -> Option<Kind> {
    Some(match name {
        "cx" | "cy" | "r" | "rx" | "ry" | "x" | "y" | "x1" | "y1" | "x2" | "y2" | "width" | "height" | "stroke-width" | "opacity"
        | "fill-opacity" | "stroke-opacity" | "offset" | "stop-opacity" => Kind::Number,
        "d" => Kind::Path,
        "points" => Kind::Points,
        "transform" | "gradientTransform" => Kind::Transform,
        "viewBox" => Kind::ViewBox,
        "fill" | "stroke" | "stop-color" => Kind::Paint,
        "id" => Kind::Id,
        "stroke-linecap" => Kind::Words(&["butt", "round", "square"]),
        "stroke-linejoin" => Kind::Words(&["miter", "round", "bevel"]),
        "fill-rule" | "clip-rule" => Kind::Words(&["nonzero", "evenodd"]),
        "gradientUnits" => Kind::Words(&["userSpaceOnUse", "objectBoundingBox"]),
        _ => return None,
    })
}

fn hex_color(value: &str) -> bool {
    value.strip_prefix('#').is_some_and(|hex| matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn plain_id(id: &str) -> bool {
    id.bytes().next().is_some_and(|first| first.is_ascii_alphabetic()) && id.len() <= 32
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn value_ok(kind: Kind, value: &str) -> bool {
    let chars = |allowed: &dyn Fn(u8) -> bool| value.len() <= 4096 && value.bytes().all(allowed);
    match kind {
        Kind::Number => value.len() <= 24 && !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit() || b".-+eE%".contains(&byte)),
        Kind::Path => chars(&|byte| byte.is_ascii_digit() || b"MmLlHhVvCcSsQqTtAaZz .,+-eE".contains(&byte) || byte.is_ascii_whitespace()),
        Kind::Points => chars(&|byte| byte.is_ascii_digit() || b" .,+-eE".contains(&byte) || byte.is_ascii_whitespace()),
        Kind::Transform => chars(&|byte| byte.is_ascii_alphanumeric() || b" .,+-()".contains(&byte) || byte.is_ascii_whitespace()),
        Kind::ViewBox => value.split_ascii_whitespace().collect::<Vec<_>>() == ["0", "0", "24", "24"],
        Kind::Paint => {
            matches!(value, "none" | "currentColor") || hex_color(value)
                || value.strip_prefix("url(#").and_then(|rest| rest.strip_suffix(')')).is_some_and(plain_id)
        }
        Kind::Id => plain_id(value),
        Kind::Words(words) => words.contains(&value),
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str { &self.text[self.at..] }
    fn skip_space(&mut self) { self.at += self.rest().len() - self.rest().trim_start().len(); }
    fn eat(&mut self, token: &str) -> bool {
        let found = self.rest().starts_with(token);
        if found { self.at += token.len(); }
        found
    }
    fn name(&mut self) -> &'a str {
        let rest = self.rest();
        let length = rest.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b':' || *byte == b'_').count();
        self.at += length;
        &rest[..length]
    }
}

// Parses one SVG and rebuilds it from the allowlist. Anything outside it (other elements, scripts, styles, links, event handlers,
// entities, DOCTYPE, comments, CDATA, text, non-ASCII, a viewBox other than 0 0 24 24) rejects the whole icon; only plain
// attributes outside the allowlist (class, aria-*, version) are dropped. The result is always `<svg xmlns=... viewBox=...>`.
pub fn sanitize_svg(input: &str) -> Result<String, &'static str> {
    const BAD: &str = "unsupported svg";
    if input.len() > MAX_BYTES || !input.is_ascii() || input.contains('&') { return Err(BAD); }
    let mut reader = Reader { text: input, at: 0 };
    reader.skip_space();
    if reader.rest().starts_with("<?xml") {
        let end = reader.rest().find("?>").ok_or(BAD)?;
        if reader.rest()[1..end].contains('<') { return Err(BAD); }
        reader.at += end + 2;
    }
    let (mut out, mut stack, mut count) = (String::new(), Vec::<&str>::new(), 0usize);
    let mut ids = std::collections::HashSet::new();
    let mut gradients = std::collections::HashSet::new();
    loop {
        reader.skip_space();
        if reader.rest().is_empty() { break; }
        if !reader.eat("<") { return Err(BAD); }
        if reader.eat("/") {
            let name = reader.name();
            reader.skip_space();
            if !reader.eat(">") || stack.pop() != Some(name) { return Err(BAD); }
            out.push_str(&format!("</{name}>"));
            if stack.is_empty() { break; }
            continue;
        }
        let name = reader.name();
        count += 1;
        if !ELEMENTS.contains(&name) || count > MAX_ELEMENTS || stack.len() >= MAX_DEPTH || (stack.is_empty() != (name == "svg")) {
            return Err(BAD);
        }
        out.push('<');
        out.push_str(name);
        let mut seen = Vec::new();
        let mut view_box = false;
        let self_closing = loop {
            reader.skip_space();
            if reader.eat("/>") { break true; }
            if reader.eat(">") { break false; }
            let attr = reader.name();
            reader.skip_space();
            if attr.is_empty() || !reader.eat("=") { return Err(BAD); }
            reader.skip_space();
            let quote = if reader.eat("\"") { '"' } else if reader.eat("'") { '\'' } else { return Err(BAD); };
            let end = reader.rest().find(quote).ok_or(BAD)?;
            let value = reader.rest()[..end].trim();
            reader.at += end + 1;
            if value.contains('<') || seen.contains(&attr) { return Err(BAD); }
            seen.push(attr);
            let lower = attr.to_ascii_lowercase();
            if lower.starts_with("on") || lower.contains("href") || lower == "style" || lower == "src" || lower.starts_with("xlink") {
                return Err(BAD);
            }
            if attr == "xmlns" {
                if value != "http://www.w3.org/2000/svg" || name != "svg" { return Err(BAD); }
                continue;
            }
            let Some(kind) = attribute(attr) else {
                if attr.contains(':') { return Err(BAD); }
                continue;
            };
            if !value_ok(kind, value) { return Err(BAD); }
            if attr == "id" && !ids.insert(value.to_owned()) { return Err(BAD); }
            if attr == "id" && name.ends_with("Gradient") { gradients.insert(value.to_owned()); }
            if attr == "viewBox" { view_box = true; if name != "svg" { return Err(BAD); } continue; }
            out.push_str(&format!(" {attr}=\"{value}\""));
        };
        if name == "svg" {
            if !view_box { return Err(BAD); }
            out.push_str(" xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"");
        }
        if self_closing {
            out.push_str("/>");
            if stack.is_empty() { break; }
        } else {
            out.push('>');
            stack.push(name);
        }
    }
    reader.skip_space();
    if !stack.is_empty() || !reader.rest().is_empty() || !out.starts_with("<svg") || out.len() > MAX_BYTES { return Err(BAD); }
    Ok(fix_paint_urls(out, &gradients))
}

// A fill/stroke pointing at an id that no gradient in this SVG declares would paint nothing useful, so it becomes none.
fn fix_paint_urls(mut out: String, gradients: &std::collections::HashSet<String>) -> String {
    for attr in ["fill", "stroke"] {
        let marker = format!(" {attr}=\"url(#");
        let mut from = 0;
        while let Some(found) = out[from..].find(&marker) {
            let start = from + found + marker.len();
            let end = start + out[start..].find(")\"").unwrap_or(0);
            if gradients.contains(&out[start..end]) { from = end; continue; }
            out.replace_range(from + found + attr.len() + 3..end + 1, "none");
            from += found + 1;
        }
    }
    out
}

pub fn id_of(svg: &str) -> String {
    Sha256::new().chain_update(svg).finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn valid_id(id: &str) -> bool { id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) }

pub fn dir(app: &AppHandle) -> PathBuf { app.state::<Mutex<Accounts>>().lock().unwrap().home.join(".frugal-deck").join("icons") }

fn now() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs()) }

// Saves a sanitized icon and returns its entry. An icon already in the library keeps its first name and date.
pub fn library_add(dir: &Path, name: &str, svg: &str, at: u64) -> Result<Value, String> {
    let svg = sanitize_svg(svg).map_err(str::to_owned)?;
    let name = name.trim();
    if name.encode_utf16().count() > NAME_UTF16 { return Err(crate::i18n::t("error.invalid-request", &[])); }
    let id = id_of(&svg);
    let _guard = LIBRARY.lock().unwrap();
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let index = dir.join("index.json");
    let mut entries = read_json(&index, json!([]));
    let list = entries.as_array_mut().ok_or_else(|| crate::i18n::t("error.invalid-request", &[]))?;
    let entry = match list.iter().find(|entry| entry["id"] == id.as_str()) {
        Some(entry) => entry.clone(),
        None => {
            std::fs::write(dir.join(format!("{id}.svg")), &svg).map_err(|error| error.to_string())?;
            let entry = json!({"id": id, "name": name, "at": at});
            list.push(entry.clone());
            write_json(&index, &entries).map_err(|error| error.to_string())?;
            entry
        }
    };
    Ok(json!({"id": entry["id"], "name": entry["name"], "at": entry["at"], "svg": svg}))
}

// Newest first. Each file is sanitized again on the way out, so a file edited on disk never reaches the UI unchecked.
pub fn library_list(dir: &Path) -> Vec<Value> { library_load(dir).unwrap_or_default() }

// Same as library_list, but an unreadable or corrupt index is an error instead of an empty library.
pub fn library_load(dir: &Path) -> Result<Vec<Value>, String> {
    let _guard = LIBRARY.lock().unwrap();
    let mut entries = crate::accounts::read_strict(&dir.join("index.json"), json!([])).map_err(|error| error.to_string())?;
    let mut list: Vec<Value> = entries.as_array_mut().map(std::mem::take).unwrap_or_default().into_iter().filter_map(|entry| {
        let id = entry["id"].as_str().filter(|id| valid_id(id))?;
        let svg = sanitize_svg(&std::fs::read_to_string(dir.join(format!("{id}.svg"))).ok()?).ok()?;
        Some(json!({"id": id, "name": entry["name"].as_str().unwrap_or(""), "at": entry["at"].as_u64().unwrap_or(0), "svg": svg}))
    }).collect();
    list.sort_by_key(|entry| std::cmp::Reverse(entry["at"].as_u64().unwrap_or(0)));
    Ok(list)
}

pub fn library_remove(dir: &Path, id: &str) -> Result<(), String> {
    if !valid_id(id) { return Err(crate::i18n::t("error.invalid-request", &[])); }
    let _guard = LIBRARY.lock().unwrap();
    let index = dir.join("index.json");
    let mut entries = read_json(&index, json!([]));
    if let Some(list) = entries.as_array_mut() {
        list.retain(|entry| entry["id"] != id);
        write_json(&index, &entries).map_err(|error| error.to_string())?;
    }
    match std::fs::remove_file(dir.join(format!("{id}.svg"))) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    }
}

pub fn save_all(dir: &Path, name: &str, svgs: Vec<String>) -> Vec<Value> {
    let at = now();
    let mut saved: Vec<Value> = Vec::new();
    for svg in svgs {
        match library_add(dir, name, &svg, at) {
            Ok(entry) if !saved.iter().any(|known| known["id"] == entry["id"]) => saved.push(entry),
            Ok(_) => {}
            Err(error) => crate::debug_log!("summary", "generated icon dropped: {error}"),
        }
    }
    saved
}

#[tauri::command]
pub async fn sidebar_icon_library(app: AppHandle) -> Result<Vec<Value>, String> {
    let dir = dir(&app);
    tauri::async_runtime::spawn_blocking(move || library_load(&dir)).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn sidebar_icon_library_remove(app: AppHandle, id: String) -> Result<(), String> {
    let dir = dir(&app);
    tauri::async_runtime::spawn_blocking(move || library_remove(&dir, &id)).await.map_err(|error| error.to_string())?
}

// Puts a removed icon back (the undo of a removal), with its original name and date.
#[tauri::command]
pub async fn sidebar_icon_library_add(app: AppHandle, name: String, svg: String, at: u64) -> Result<Value, String> {
    let dir = dir(&app);
    tauri::async_runtime::spawn_blocking(move || library_add(&dir, &name, &svg, at)).await.map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#f90"/><stop offset="1" stop-color="#09f"/></linearGradient></defs><g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 12 L12 4 l8 8 Z" fill="url(#g)"/><circle cx="12" cy="12" r="3" opacity="0.5"/></g></svg>"##;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("frugal-icons-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn keeps_a_clean_icon() {
        let clean = sanitize_svg(GOOD).unwrap();
        assert!(clean.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">"#) && clean.ends_with("</svg>"));
        assert!(clean.contains(r##"stop-color="#f90""##) && clean.contains(r##"fill="url(#g)""##) && clean.contains("currentColor"));
        assert_eq!(sanitize_svg(&clean).unwrap(), clean);
        assert_eq!(sanitize_svg(&format!("<?xml version=\"1.0\"?>\n{GOOD}\n")).unwrap(), clean);
        assert!(sanitize_svg(r#"<svg viewBox='0 0 24 24'><rect x="1" y="1" width="9" height="9" class="a" aria-hidden="true"></rect></svg>"#).unwrap().contains(r#"<rect x="1""#));
    }

    #[test]
    fn rejects_active_content() {
        let wrap = |inner: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">{inner}</svg>"#);
        for inner in [
            "<script>alert(1)</script>",
            "<style>*{fill:red}</style>",
            "<foreignObject><div/></foreignObject>",
            r#"<image href="https://evil.test/a.png"/>"#,
            r##"<use href="#a"/>"##,
            r#"<use xlink:href="data:image/svg+xml;base64,AAAA"/>"#,
            r#"<a href="javascript:alert(1)"><path d="M0 0"/></a>"#,
            r#"<animate attributeName="x"/>"#,
            r#"<path d="M0 0" onload="alert(1)"/>"#,
            r#"<path d="M0 0" ONCLICK="alert(1)"/>"#,
            r#"<path d="M0 0" style="fill:url(https://evil.test/x)"/>"#,
            r#"<path d="M0 0" href="x"/>"#,
            r#"<path d="M0 0" fill="url(https://evil.test/x)"/>"#,
            r#"<path d="M0 0" fill="red"/>"#,
            r##"<path d="M0 0" fill="#12"/>"##,
            r#"<path d="M0 0" stroke="url(#a) red"/>"#,
            r#"<path d="M0 0" stroke="javascript:alert(1)"/>"#,
            r#"<path d="M0 0 script" />"#,
            r#"<path d="M0 0" d="M1 1"/>"#,
            r#"<path d="M0 0" xlink:foo="x"/>"#,
            r#"<path id="a b"/>"#,
            r#"<path id="a"/><path id="a"/>"#,
            r#"<path d="M0 0"/>text<path d="M0 0"/>"#,
            "<!-- hidden --><path d=\"M0 0\"/>",
            "<![CDATA[x]]>",
            "<path d=\"M0 0\"/>&lt;",
            "<g><path d=\"M0 0\"/></path></g>",
            "<g>",
            r#"<path d="M0 0">"#,
        ] {
            assert!(sanitize_svg(&wrap(inner)).is_err(), "{inner}");
        }
    }

    #[test]
    fn drops_paint_urls_without_a_gradient() {
        let orphan = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M0 0" fill="url(#missing)" stroke="url(#g)"/></svg>"##;
        let clean = sanitize_svg(orphan).unwrap();
        assert!(clean.contains(r#"fill="none""#) && clean.contains(r#"stroke="none""#) && !clean.contains("url("));
        let rect = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect id="r" width="2" height="2"/><path d="M0 0" fill="url(#r)"/></svg>"##;
        assert!(!sanitize_svg(rect).unwrap().contains("url("));
        assert!(sanitize_svg(GOOD).unwrap().contains(r##"fill="url(#g)""##));
    }

    #[test]
    fn rejects_bad_documents() {
        for svg in [
            "",
            "not svg",
            "<path d=\"M0 0\"/>",
            r#"<!DOCTYPE svg [<!ENTITY x "y">]><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"/>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"/><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"/>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"/><script/>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#,
            r#"<svg xmlns="http://evil.test/ns" viewBox="0 0 24 24"></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><svg viewBox="0 0 24 24"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><path d="M0 0&#x41;"/></g></svg>"#,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M0 0" fill="#ffff"></path></svg>é"##,
        ] {
            assert!(sanitize_svg(svg).is_err(), "{svg}");
        }
    }

    #[test]
    fn caps_size_and_shape() {
        let wrap = |inner: String| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">{inner}</svg>"#);
        assert!(sanitize_svg(&wrap(format!(r#"<path d="{}"/>"#, "M0 0 ".repeat(MAX_BYTES)))).is_err());
        assert!(sanitize_svg(&wrap("<g>".repeat(MAX_DEPTH + 1) + &"</g>".repeat(MAX_DEPTH + 1))).is_err());
        assert!(sanitize_svg(&wrap("<g/>".repeat(MAX_ELEMENTS))).is_err());
        assert!(sanitize_svg(&wrap("<g/>".repeat(MAX_ELEMENTS - 2))).is_ok());
    }

    #[test]
    fn library_saves_lists_and_removes() {
        let dir = temp("library");
        let first = library_add(&dir, " InkaNode ", GOOD, 10).unwrap();
        let again = library_add(&dir, "Other", GOOD, 20).unwrap();
        assert_eq!(first["id"], again["id"]);
        assert_eq!(again["name"], "InkaNode");
        assert_eq!(first["id"].as_str().unwrap().len(), 64);
        let other = r##"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="#fff"/></svg>"##;
        library_add(&dir, "Deck", other, 30).unwrap();
        assert!(library_add(&dir, "Deck", "<svg><script/></svg>", 30).is_err());
        let list = library_list(&dir);
        assert_eq!(list.iter().map(|entry| entry["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Deck", "InkaNode"]);
        // A file replaced on disk by something unsafe is dropped from the list.
        let id = first["id"].as_str().unwrap();
        std::fs::write(dir.join(format!("{id}.svg")), "<svg><script/></svg>").unwrap();
        assert_eq!(library_list(&dir).len(), 1);
        library_remove(&dir, list[0]["id"].as_str().unwrap()).unwrap();
        assert!(library_list(&dir).is_empty());
        assert!(library_remove(&dir, "../../x").is_err());
        library_remove(&dir, id).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_all_drops_bad_and_duplicate_icons() {
        let dir = temp("save-all");
        let saved = save_all(&dir, "Deck", vec![GOOD.into(), "<svg><script/></svg>".into(), GOOD.into()]);
        assert_eq!(saved.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
