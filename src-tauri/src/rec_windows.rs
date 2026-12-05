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
    RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VIRTUAL_KEY, VK_D,
    VK_M, VK_N, VK_P, VK_R,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowDisplayAffinity, SetWindowPos,
    HWND_TOPMOST, MSG, PM_NOREMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WM_HOTKEY, WM_QUIT,
};

const HOTKEYS: [(VIRTUAL_KEY, &str); 5] = [
    (VK_R, "stop"),
    (VK_P, "pause"),
    (VK_D, "pen"),
    (VK_N, "note"),
    (VK_M, "mic"),
];

static WINDOWS: Mutex<()> = Mutex::new(());
static REC_TAB: Mutex<RecTab> = Mutex::new(RecTab {
    loaded: false,
    pending: None,
});
static HOTKEY_THREAD: Mutex<Option<HotkeyThread>> = Mutex::new(None);

struct RecTab {
    loaded: bool,
    pending: Option<String>,
}

struct HotkeyThread {
    id: u32,
    join: JoinHandle<()>,
    failed: Vec<String>,
}

#[derive(Deserialize)]
pub struct Rect {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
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

    if label == "rec" {
        let window = builder
            .title("Deck Rec")
            .inner_size(1080.0, 700.0)
            .min_inner_size(760.0, 520.0)
            .center()
            .background_color(Color(0x14, 0x17, 0x1b, 0xff))
            .on_page_load(|window, page| {
                let mut tab = REC_TAB.lock().unwrap();
                tab.loaded = page.event() == PageLoadEvent::Finished;
                if tab.loaded {
                    if let Some(pending) = tab.pending.take() {
                        let _ = window.emit_to("rec", "rec-tab", json!({ "tab": pending }));
                    }
                }
            })
            .build()?;
        let rec = window.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = rec.hide();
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

#[tauri::command]
pub async fn rec_open(app: AppHandle, tab: Option<String>) -> Value {
    response((|| {
        if tab
            .as_deref()
            .is_some_and(|tab| !matches!(tab, "rec" | "lib"))
        {
            bail!("Invalid recorder tab");
        }
        let _windows = WINDOWS.lock().unwrap();
        let window = match app.get_webview_window("rec") {
            Some(window) => window,
            None => build_window(&app, "rec")?,
        };
        window.show()?;
        window.unminimize()?;
        window.set_focus()?;
        if let Some(tab) = tab {
            // The first invocation can arrive before the renderer registers its listener.
            let mut state = REC_TAB.lock().unwrap();
            if state.loaded {
                window.emit_to("rec", "rec-tab", json!({ "tab": tab }))?;
            } else {
                state.pending = Some(tab);
            }
        }
        Ok(json!({ "ok": true }))
    })())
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
        let _windows = WINDOWS.lock().unwrap();
        let (window, created) = match app.get_webview_window(&label) {
            Some(window) => (window, false),
            None if show => (build_window(&app, &label)?, true),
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
            window.set_position(PhysicalPosition::new(rect.x, rect.y))?;
            window.set_size(PhysicalSize::new(rect.w, rect.h))?;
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

// Puts the camera and then the bar back over the ink, without taking the focus from it.
// set_always_on_top does nothing on a window that is already on top.
#[tauri::command]
pub async fn rec_raise(app: AppHandle) -> Value {
    response((|| {
        for label in ["rec-cam", "rec-bar"] {
            if let Some(window) = app.get_webview_window(label) {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                unsafe { SetWindowPos(window.hwnd()?, Some(HWND_TOPMOST), 0, 0, 0, 0, flags)? };
            }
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

fn run_hotkeys(app: AppHandle, ready: mpsc::Sender<(u32, Vec<String>)>) {
    let mut message = MSG::default();
    let mut registered = Vec::new();
    let mut failed = Vec::new();
    let modifiers = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
    unsafe {
        // Create a message queue before publishing the thread ID to rec_hotkeys(false).
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        for (index, &(key, _)) in HOTKEYS.iter().enumerate() {
            let id = index as i32;
            match RegisterHotKey(None, id, modifiers, u32::from(key.0)) {
                Ok(()) => registered.push(id),
                Err(_) => failed.push(format!("Ctrl+Shift+{}", char::from(key.0 as u8))),
            }
        }
        if ready.send((GetCurrentThreadId(), failed)).is_ok() {
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                if message.message == WM_HOTKEY {
                    if let Some((_, action)) = HOTKEYS.get(message.wParam.0) {
                        let _ = app.emit("rec-hotkey", json!({ "action": action }));
                    }
                }
            }
        }
        for id in registered {
            let _ = UnregisterHotKey(None, id);
        }
    }
}

#[tauri::command]
pub async fn rec_hotkeys(app: AppHandle, on: bool) -> Value {
    response((|| {
        let mut active = HOTKEY_THREAD.lock().unwrap();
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
                    .name("rec-hotkeys".into())
                    .spawn(move || run_hotkeys(app, send))?;
                let (id, failed) = ready.recv()?;
                *active = Some(HotkeyThread { id, join, failed });
            }
            return Ok(json!({ "ok": true, "failed": active.as_ref().unwrap().failed }));
        }
        if let Some(thread) = active.as_ref() {
            unsafe { PostThreadMessageW(thread.id, WM_QUIT, WPARAM(0), LPARAM(0))? };
            if active.take().unwrap().join.join().is_err() {
                bail!("Recorder hotkey thread panicked");
            }
        }
        Ok(json!({ "ok": true, "failed": [] }))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
