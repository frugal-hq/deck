use anyhow::{bail, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{mpsc, Mutex};
use std::thread::{self, JoinHandle};
use tauri::webview::{Color, PageLoadEvent, PermissionKind, PermissionResponse};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN,
    MOD_SHIFT, VIRTUAL_KEY, VK_D, VK_M, VK_N, VK_P, VK_R,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowDisplayAffinity, SetWindowPos,
    HWND_TOPMOST, MSG, PM_NOREMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WM_HOTKEY, WM_QUIT,
};

const HOTKEYS: [(VIRTUAL_KEY, &str); 5] = [
    (VK_R, "stop"),
    (VK_P, "pause"),
    (VK_D, "pen"),
    (VK_N, "note"),
    (VK_M, "mic"),
];

static REC_TAB: Mutex<Pending> = Mutex::new(Pending {
    loaded: false,
    event: None,
});
static SNAP_START: Mutex<Pending> = Mutex::new(Pending {
    loaded: false,
    event: None,
});
static REC_KEYS: Hotkeys = Hotkeys {
    name: "rec-hotkeys",
    modifiers: HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0),
    keys: &HOTKEYS,
    custom: Mutex::new(None),
    pressed: rec_pressed,
    thread: Mutex::new(None),
};

// An event for Deck Rec's or Deck Snap's window, kept until its page has loaded.
struct Pending {
    loaded: bool,
    event: Option<(&'static str, Value)>,
}

pub(crate) struct HotkeyThread {
    id: u32,
    join: JoinHandle<()>,
    failed: Vec<String>,
}

// Global hotkeys on a thread of their own while they are on; `pressed` gets each key's action.
pub(crate) struct Hotkeys {
    pub name: &'static str,
    pub modifiers: HOT_KEY_MODIFIERS,
    pub keys: &'static [(VIRTUAL_KEY, &'static str)],
    // Replaces `modifiers` and the first key when the user picked other keys.
    pub custom: Mutex<Option<(HOT_KEY_MODIFIERS, VIRTUAL_KEY)>>,
    pub pressed: fn(&AppHandle, &str),
    pub thread: Mutex<Option<HotkeyThread>>,
}

#[derive(Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

fn pending(label: &str) -> &'static Mutex<Pending> {
    if label == "snap" {
        &SNAP_START
    } else {
        &REC_TAB
    }
}

// Emits to a tool window now, or once its page loads: the first invocation can arrive before the renderer listens.
pub(crate) fn deliver(window: &WebviewWindow, event: &'static str, payload: Value) -> Result<()> {
    {
        let mut state = pending(window.label()).lock().unwrap();
        if !state.loaded {
            state.event = Some((event, payload));
            return Ok(());
        }
    }
    window.emit_to(window.label(), event, payload)?;
    Ok(())
}

fn is_overlay(label: &str) -> bool {
    matches!(label, "rec-bar" | "rec-ink" | "rec-frame" | "rec-cam")
}

fn response(result: Result<Value>) -> Value {
    result.unwrap_or_else(|error| json!({ "error": error.to_string() }))
}

fn build_window(app: &AppHandle, label: &str) -> Result<WebviewWindow> {
    let builder = WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::App(format!("src/renderer/{label}.html").into()),
    )
    .visible(false)
    .focused(false)
    .decorations(false)
    // Same http origin as the main window, so localStorage (settings, locale) is shared.
    .on_navigation(|url| url.scheme() == "http" && url.host_str() == Some("tauri.localhost"))
    .on_permission_request(|_, kind| match kind {
        PermissionKind::Camera | PermissionKind::Microphone => PermissionResponse::Allow,
        _ => PermissionResponse::Default,
    });

    if matches!(label, "rec" | "snap") {
        // Deck Snap starts as its launcher and sizes itself to each view (snap.mjs).
        let builder = if label == "rec" {
            builder
                .title("Deck Rec")
                .inner_size(1080.0, 700.0)
                .min_inner_size(760.0, 520.0)
        } else {
            builder.title("Deck Snap").inner_size(640.0, 400.0)
        };
        let window = builder
            .center()
            .background_color(Color(0x14, 0x17, 0x1b, 0xff))
            .on_page_load(|window, page| {
                let event = {
                    let mut state = pending(window.label()).lock().unwrap();
                    state.loaded = page.event() == PageLoadEvent::Finished;
                    if state.loaded { state.event.take() } else { None }
                };
                if let Some((event, payload)) = event {
                    let _ = window.emit_to(window.label(), event, payload);
                }
            })
            .build()?;
        let tool = window.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = tool.hide();
            }
        });
        Ok(window)
    } else {
        Ok(builder
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focusable(label != "rec-frame")
            .resizable(label != "rec-bar")
            .build()?)
    }
}

fn get_or_build_window(app: &AppHandle, label: &str) -> Result<(WebviewWindow, bool)> {
    if let Some(window) = app.get_webview_window(label) {
        return Ok((window, false));
    }

    // Build on the calling thread: queueing onto the UI thread and waiting deadlocks when the caller is the UI thread.
    // Two callers racing on the same label: the loser's build fails and it takes the winner's window.
    match build_window(app, label) {
        Ok(window) => Ok((window, true)),
        Err(error) => app.get_webview_window(label).map(|window| (window, false)).ok_or(error),
    }
}

#[tauri::command]
pub async fn rec_open(app: AppHandle, tab: Option<String>) -> Value {
    response((|| {
        if tab
            .as_deref()
            .is_some_and(|tab| !matches!(tab, "rec" | "lib"))
        {
            bail!("Invalid recorder tab");
        }
        let window = open_tool(&app, "rec", true)?;
        if let Some(tab) = tab {
            deliver(&window, "rec-tab", json!({ "tab": tab }))?;
        }
        Ok(json!({ "ok": true }))
    })())
}

// Deck Rec's or Deck Snap's window, built hidden the first time; `show` brings it to the front.
pub(crate) fn open_tool(app: &AppHandle, label: &str, show: bool) -> Result<WebviewWindow> {
    let (window, _) = get_or_build_window(app, label)?;
    if show {
        window.show()?;
        window.unminimize()?;
        window.set_focus()?;
    }
    Ok(window)
}

#[tauri::command]
pub async fn rec_window(
    app: AppHandle,
    label: String,
    show: bool,
    rect: Option<Rect>,
    exclude: Option<bool>,
    click_through: Option<bool>,
) -> Value {
    response((|| {
        if !is_overlay(&label) {
            bail!("Invalid recorder overlay label: {label}");
        }
        if rect.as_ref().is_some_and(|rect| rect.w == 0 || rect.h == 0) {
            bail!("Recorder overlay dimensions must be positive");
        }
        let (window, created) = match app.get_webview_window(&label) {
            Some(window) => (window, false),
            None if show => get_or_build_window(&app, &label)?,
            None => return Ok(json!({ "ok": true })),
        };
        if !show {
            window.hide()?;
        }
        if let Some(exclude) = exclude {
            let affinity = if exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            unsafe { SetWindowDisplayAffinity(window.hwnd()?, affinity)? };
        }
        if let Some(rect) = rect {
            if label == "rec-frame" {
                // Move and resize together so the old frame never extends past the new target. Landing on a monitor
                // with another scale sends WM_DPICHANGED, and the window rescales its size and spills onto the next
                // monitor: the second call puts it back on the exact target, now at the right scale.
                let flags = SWP_NOACTIVATE | SWP_NOZORDER;
                for _ in 0..2 {
                    unsafe {
                        SetWindowPos(window.hwnd()?, None, rect.x, rect.y, rect.w.try_into()?, rect.h.try_into()?, flags)?;
                    }
                }
            } else {
                window.set_position(PhysicalPosition::new(rect.x, rect.y))?;
                window.set_size(PhysicalSize::new(rect.w, rect.h))?;
            }
        }
        if let Some(ignore) = click_through.or_else(|| {
            (created && matches!(label.as_str(), "rec-ink" | "rec-frame")).then_some(true)
        }) {
            window.set_ignore_cursor_events(ignore)?;
        }
        if show {
            window.set_always_on_top(true)?;
            window.show()?;
        }
        Ok(json!({ "ok": true }))
    })())
}

// Orders the ink and camera below the controls without taking focus.
// set_always_on_top does nothing on a window that is already on top.
#[tauri::command]
pub async fn rec_raise(app: AppHandle, draw_over_camera: bool) -> Value {
    response((|| {
        // Snapshot the registry before querying HWNDs or sending window messages.
        let windows = app.webview_windows();
        let labels = if draw_over_camera {
            ["rec-cam", "rec-ink", "rec-bar"]
        } else {
            ["rec-ink", "rec-cam", "rec-bar"]
        };
        let hwnds = labels
            .into_iter()
            .filter_map(|label| windows.get(label))
            .map(|window| window.hwnd())
            .collect::<tauri::Result<Vec<_>>>()?;
        for hwnd in hwnds {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags)? };
        }
        Ok(json!({ "ok": true }))
    })())
}

#[tauri::command]
pub fn rec_size(window: WebviewWindow, width: f64, height: f64) -> Value {
    response((|| {
        if !matches!(window.label(), "rec-bar" | "rec-cam") {
            bail!("Only rec-bar and rec-cam can resize themselves");
        }
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            bail!("Recorder window dimensions must be finite and positive");
        }
        window.set_size(LogicalSize::new(width, height))?;
        Ok(json!({ "ok": true }))
    })())
}

#[tauri::command]
pub fn rec_hwnd(app: AppHandle, label: String) -> Value {
    response((|| {
        let Some(window) = app.get_webview_window(&label) else {
            bail!("Window does not exist: {label}");
        };
        Ok(json!({ "ok": true, "hwnd": window.hwnd()?.0 as isize }))
    })())
}

fn rec_pressed(app: &AppHandle, action: &str) {
    let _ = app.emit("rec-hotkey", json!({ "action": action }));
}

// Keys a global hotkey takes besides letters, digits and F1-F24: the name the renderer sends and the virtual-key code.
const NAMED_KEYS: &[(&str, u16)] = &[
    ("Space", 0x20), ("Enter", 0x0D), ("Tab", 0x09), ("Insert", 0x2D), ("Delete", 0x2E), ("Home", 0x24), ("End", 0x23),
    ("PageUp", 0x21), ("PageDown", 0x22), ("ArrowLeft", 0x25), ("ArrowUp", 0x26), ("ArrowRight", 0x27), ("ArrowDown", 0x28),
];

fn key_code(name: &str) -> Option<VIRTUAL_KEY> {
    if let Some(&(_, code)) = NAMED_KEYS.iter().find(|(known, _)| *known == name) {
        return Some(VIRTUAL_KEY(code));
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_uppercase() || c.is_ascii_digit() => Some(VIRTUAL_KEY(c as u16)),
        (Some('F'), Some(_)) if name[1..].bytes().all(|b| b.is_ascii_digit()) => {
            name[1..].parse::<u16>().ok().filter(|n| (1..=24).contains(n)).map(|n| VIRTUAL_KEY(0x6F + n))
        }
        _ => None,
    }
}

fn key_name(key: VIRTUAL_KEY) -> String {
    if let Some((name, _)) = NAMED_KEYS.iter().find(|(_, code)| *code == key.0) {
        return (*name).to_string();
    }
    match key.0 {
        0x70..=0x87 => format!("F{}", key.0 - 0x6F),
        code => char::from(code as u8).to_string(),
    }
}

// "Ctrl+Shift+K" as global hotkey keys. None for a combo Windows cannot register here: no Ctrl or Alt (it would take
// plain typing), a repeated or unknown modifier, or a key outside letters, digits, F1-F24 and `NAMED_KEYS`.
pub(crate) fn parse_combo(text: &str) -> Option<(HOT_KEY_MODIFIERS, VIRTUAL_KEY)> {
    let mut parts: Vec<&str> = text.split('+').collect();
    let key = key_code(parts.pop()?)?;
    let mut modifiers = 0;
    for part in parts {
        let bit = match part {
            "Ctrl" => MOD_CONTROL.0,
            "Alt" => MOD_ALT.0,
            "Shift" => MOD_SHIFT.0,
            "Meta" => MOD_WIN.0,
            _ => return None,
        };
        if modifiers & bit != 0 {
            return None;
        }
        modifiers |= bit;
    }
    (modifiers & (MOD_CONTROL.0 | MOD_ALT.0) != 0).then_some((HOT_KEY_MODIFIERS(modifiers), key))
}

// How a key that failed to register is reported: "Ctrl+Shift+R".
fn combo(modifiers: HOT_KEY_MODIFIERS, key: VIRTUAL_KEY) -> String {
    let names = [(MOD_CONTROL, "Ctrl+"), (MOD_ALT, "Alt+"), (MOD_SHIFT, "Shift+"), (MOD_WIN, "Meta+")];
    let held: String = names
        .iter()
        .filter(|(modifier, _)| modifiers.0 & modifier.0 != 0)
        .map(|(_, name)| *name)
        .collect();
    format!("{held}{}", key_name(key))
}

fn run_hotkeys(app: AppHandle, set: &'static Hotkeys, ready: mpsc::Sender<(u32, Vec<String>)>) {
    let mut message = MSG::default();
    let mut registered = Vec::new();
    let mut failed = Vec::new();
    let (base, keys): (HOT_KEY_MODIFIERS, Vec<(VIRTUAL_KEY, &str)>) = match *set.custom.lock().unwrap() {
        Some((modifiers, key)) => (modifiers, vec![(key, set.keys[0].1)]),
        None => (set.modifiers, set.keys.to_vec()),
    };
    let modifiers = base | MOD_NOREPEAT;
    unsafe {
        // Create a message queue before publishing the thread ID to hotkeys(false).
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        for (index, &(key, _)) in keys.iter().enumerate() {
            let id = index as i32;
            match RegisterHotKey(None, id, modifiers, u32::from(key.0)) {
                Ok(()) => registered.push(id),
                Err(_) => failed.push(combo(base, key)),
            }
        }
        if ready.send((GetCurrentThreadId(), failed)).is_ok() {
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                if message.message == WM_HOTKEY {
                    if let Some((_, action)) = keys.get(message.wParam.0) {
                        (set.pressed)(&app, action);
                    }
                }
            }
        }
        for id in registered {
            let _ = UnregisterHotKey(None, id);
        }
    }
}

// Turns a set of global hotkeys on or off; on answers the keys another app already holds.
pub(crate) fn hotkeys(app: AppHandle, on: bool, set: &'static Hotkeys) -> Result<Value> {
    let mut active = set.thread.lock().unwrap();
    if active
        .as_ref()
        .is_some_and(|thread| thread.join.is_finished())
    {
        let _ = active.take().unwrap().join.join();
    }
    if on {
        if active.is_none() {
            let (send, ready) = mpsc::channel();
            let join = thread::Builder::new()
                .name(set.name.into())
                .spawn(move || run_hotkeys(app, set, send))?;
            let (id, failed) = ready.recv()?;
            *active = Some(HotkeyThread { id, join, failed });
        }
        return Ok(json!({ "ok": true, "failed": active.as_ref().unwrap().failed }));
    }
    if let Some(thread) = active.as_ref() {
        unsafe { PostThreadMessageW(thread.id, WM_QUIT, WPARAM(0), LPARAM(0))? };
        if active.take().unwrap().join.join().is_err() {
            bail!("Hotkey thread panicked: {}", set.name);
        }
    }
    Ok(json!({ "ok": true, "failed": [] }))
}

#[tauri::command]
pub async fn rec_hotkeys(app: AppHandle, on: bool) -> Value {
    response(hotkeys(app, on, &REC_KEYS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_S;

    #[test]
    fn accepts_only_recorder_overlays() {
        for label in ["rec-bar", "rec-ink", "rec-frame", "rec-cam"] {
            assert!(is_overlay(label));
        }
        for label in ["rec", "main", "rec-other", "", "Rec-bar", "rec-bar.html"] {
            assert!(!is_overlay(label));
        }
    }

    #[test]
    fn maps_hotkeys_to_recording_actions() {
        assert_eq!(
            HOTKEYS.map(|(key, action)| (key.0, action)),
            [
                (u16::from(b'R'), "stop"),
                (u16::from(b'P'), "pause"),
                (u16::from(b'D'), "pen"),
                (u16::from(b'N'), "note"),
                (u16::from(b'M'), "mic"),
            ]
        );
    }

    #[test]
    fn parses_hotkey_combos() {
        let parsed = |text| parse_combo(text).map(|(modifiers, key)| (modifiers.0, key.0));
        assert_eq!(parsed("Alt+Shift+S"), Some((MOD_ALT.0 | MOD_SHIFT.0, u16::from(b'S'))));
        assert_eq!(parsed("Ctrl+Shift+K"), Some((MOD_CONTROL.0 | MOD_SHIFT.0, u16::from(b'K'))));
        assert_eq!(parsed("Ctrl+7"), Some((MOD_CONTROL.0, u16::from(b'7'))));
        assert_eq!(parsed("Ctrl+F"), Some((MOD_CONTROL.0, u16::from(b'F'))));
        assert_eq!(parsed("Ctrl+F1"), Some((MOD_CONTROL.0, 0x70)));
        assert_eq!(parsed("Alt+F24"), Some((MOD_ALT.0, 0x87)));
        assert_eq!(parsed("Ctrl+Meta+Space"), Some((MOD_CONTROL.0 | MOD_WIN.0, 0x20)));
        assert_eq!(parsed("Alt+ArrowUp"), Some((MOD_ALT.0, 0x26)));
        for bad in ["", "S", "Alt+", "+S", "Shift+S", "Meta+S", "Ctrl+Ctrl+S", "Ctrl+s", "Ctrl+F0", "Ctrl+F25", "Ctrl+F+1", "Ctrl+;", "Ctrl+Plus", "Ctrl+Escape", "Ctrl+AB", "Super+S", "Ctrl+Alt+S+D"] {
            assert_eq!(parsed(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn names_hotkeys_the_way_the_renderer_sends_them() {
        for text in ["Alt+Shift+S", "Ctrl+Alt+Shift+Meta+F12", "Ctrl+PageDown", "Alt+9"] {
            let (modifiers, key) = parse_combo(text).unwrap();
            assert_eq!(combo(modifiers, key), text);
        }
    }

    #[test]
    fn names_failed_hotkeys_like_the_ui() {
        assert_eq!(combo(MOD_CONTROL | MOD_SHIFT, VK_R), "Ctrl+Shift+R");
        assert_eq!(combo(HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0), VK_S), "Alt+Shift+S");
    }
}
