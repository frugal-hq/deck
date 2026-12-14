// Deck Snap (snap.html): one still image of a region, a window or a screen, saved as PNG to Pictures\Deck Snap (or the
// folder chosen in Deck Snap), and the text in it, read on this device by Windows OCR. The image is Deck Rec's capture,
// one Windows Graphics Capture frame (recorder::grab), cropped here for a region.
use crate::rec_windows::{self, Hotkeys, Rect};
use crate::recorder::{self, Source};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};
use tauri_plugin_opener::OpenerExt;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_ALT, MOD_SHIFT, VK_S};
use windows_capture::monitor::Monitor;
use windows_capture::window::Window;

type Result<T> = std::result::Result<T, String>;
type Word = (String, [f32; 4]);

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
// Alt+Shift+S: Ctrl+Shift+S is Save as in most apps, Ctrl+Alt is AltGr on many keyboards, Win+Shift+S is Windows' own
// snipping, and Deck Rec holds Ctrl+Shift+R, P, D, N and M while it records.
pub(crate) static HOTKEY: Hotkeys = Hotkeys {
    name: "snap-hotkey",
    modifiers: HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0),
    keys: &[(VK_S, "capture")],
    custom: Mutex::new(None),
    pressed,
    thread: Mutex::new(None),
};

fn t(key: &str) -> String { crate::i18n::t(key, &[]) }
fn text(e: impl std::fmt::Display) -> String { e.to_string() }
fn invalid() -> String { t("error.invalid-request") }
fn reply(result: Result<Value>) -> Value { result.unwrap_or_else(|error| json!({ "error": error })) }

// The global hotkey: a capture in Deck Snap's last mode, its window shown only once there is a picture to pick from.
fn pressed(app: &AppHandle, _: &str) {
    if let Err(error) = start(app) {
        crate::debug_log!("snap", "The hotkey could not start a capture: {error}");
    }
}

fn start(app: &AppHandle) -> anyhow::Result<()> {
    let window = rec_windows::open_tool(app, "snap", false)?;
    rec_windows::deliver(&window, "snap-start", json!({}))
}

fn pointer() -> (i32, i32) {
    let mut point = windows::Win32::Foundation::POINT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point) };
    (point.x, point.y)
}

// The screen holding the point, else the first; screens are (origin, size) in physical pixels.
fn monitor_at((px, py): (i32, i32), screens: &[((i32, i32), (u32, u32))]) -> usize {
    let inside = |p: i32, from: i32, size: u32| p >= from && i64::from(p) < i64::from(from) + i64::from(size);
    screens.iter().position(|&((x, y), (w, h))| inside(px, x, w) && inside(py, y, h)).unwrap_or(0)
}

// The [x, y, width, height] part of an RGBA image, checked against its size.
fn crop(rgba: &[u8], (width, height): (u32, u32), [x, y, w, h]: [u32; 4]) -> Result<(u32, u32, Vec<u8>)> {
    let fits = |at: u32, size: u32, of: u32| size > 0 && u64::from(at) + u64::from(size) <= u64::from(of);
    if !fits(x, w, width) || !fits(y, h, height) || rgba.len() != width as usize * height as usize * 4 {
        return Err(t("error.recorder-no-source"));
    }
    let (stride, from, row) = (width as usize * 4, x as usize * 4, w as usize * 4);
    let mut out = Vec::with_capacity(row * h as usize);
    for line in rgba.chunks_exact(stride).skip(y as usize).take(h as usize) {
        out.extend_from_slice(&line[from..from + row]);
    }
    Ok((w, h, out))
}

// snap-2026-12-05-1412.png, then snap-2026-12-05-1412-2.png and on while the name is taken.
fn file_name([year, month, day, hour, minute]: [u16; 5], taken: impl Fn(&str) -> bool) -> String {
    let stem = format!("snap-{year:04}-{month:02}-{day:02}-{hour:02}{minute:02}");
    (1..).map(|n| if n == 1 { format!("{stem}.png") } else { format!("{stem}-{n}.png") }).find(|name| !taken(name)).unwrap()
}

fn now() -> [u16; 5] {
    let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    [time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute]
}

// A path from the renderer: only a PNG directly in the Snap folder.
fn owned(folder: &Path, path: &str) -> Result<PathBuf> {
    let path = PathBuf::from(path);
    let png = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
    if png && path.file_name().is_some() && path.parent() == Some(folder) { Ok(path) } else { Err(t("error.snap-not-found")) }
}

fn saved(folder: &Path, path: &str) -> Result<PathBuf> {
    owned(folder, path).and_then(|file| if file.is_file() { Ok(file) } else { Err(t("error.snap-not-found")) })
}

// An image from the renderer, as base64; anything but a PNG is refused.
fn png_bytes(png: &str) -> Result<Vec<u8>> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(png).map_err(|_| invalid())?;
    if bytes.starts_with(PNG) { Ok(bytes) } else { Err(invalid()) }
}

fn config() -> Result<PathBuf> { recorder::deck_file("snap.json").ok_or_else(|| t("error.no-user-folder")) }

// Pictures\Deck Snap, unless Deck Snap chose another folder; its own setting, apart from Deck Rec's.
fn root() -> Result<PathBuf> {
    if let Some(folder) = config().ok().and_then(|file| recorder::saved_folder(&file)) {
        return Ok(folder);
    }
    Ok(recorder::known_folder(&windows::Win32::UI::Shell::FOLDERID_Pictures)?.join("Deck Snap"))
}

// The size OCR reads: the image, scaled down to the largest side Windows takes when it is over it, and that scale.
fn fit((width, height): (u32, u32), max: u32) -> (u32, u32, f64) {
    let side = width.max(height);
    if max == 0 || side <= max {
        return (width, height, 1.0);
    }
    let scale = f64::from(max) / f64::from(side);
    let scaled = |size: u32| ((f64::from(size) * scale).round() as u32).max(1);
    (scaled(width), scaled(height), scale)
}

// What OCR read, in the image's pixels: each line with the box around its words, and the words. Blank lines are dropped.
fn shape(lines: &[(String, Vec<Word>)], scale: f64) -> Value {
    let to = |v: f32| (f64::from(v) / scale).round() as i64;
    let rect = |[x, y, w, h]: [f32; 4]| [to(x), to(y), to(x + w) - to(x), to(y + h) - to(y)];
    let boxed = |text: &str, [x, y, w, h]: [i64; 4]| json!({ "text": text, "x": x, "y": y, "w": w, "h": h });
    let lines: Vec<Value> = lines.iter().filter(|(text, _)| !text.trim().is_empty()).map(|(text, words)| {
        let boxes: Vec<[i64; 4]> = words.iter().map(|&(_, r)| rect(r)).collect();
        let edge = |pick: fn(&[i64; 4]) -> i64, max: bool| {
            let values = boxes.iter().map(pick);
            (if max { values.max() } else { values.min() }).unwrap_or(0)
        };
        let (x, y) = (edge(|b| b[0], false), edge(|b| b[1], false));
        let (right, bottom) = (edge(|b| b[0] + b[2], true), edge(|b| b[1] + b[3], true));
        let mut line = boxed(text.trim(), [x, y, right - x, bottom - y]);
        line["words"] = words.iter().zip(&boxes).map(|((word, _), b)| boxed(word, *b)).collect();
        line
    }).collect();
    let text = lines.iter().filter_map(|line| line["text"].as_str()).collect::<Vec<_>>().join("\n");
    json!({ "lines": lines, "text": text })
}

fn capture(app: &AppHandle, mut options: Value) -> Result<Value> {
    let flag = |key: &str| match &options[key] { Value::Null => Ok(false), Value::Bool(on) => Ok(*on), _ => Err(invalid()) };
    let (cursor, hide) = (flag("cursor")?, flag("hide")?);
    let monitors = Monitor::enumerate().map_err(text)?;
    let screens = monitors.iter().map(|m| Ok((recorder::monitor_origin(m), (m.width().map_err(text)?, m.height().map_err(text)?)))).collect::<Result<Vec<_>>>()?;
    if options["monitor"].is_null() {
        options["monitor"] = json!(monitor_at(pointer(), &screens));
    }
    let sizes: Vec<(u32, u32)> = screens.iter().map(|&(_, size)| size).collect();
    let source = recorder::parse_source(&options, &sizes, recorder::window_exists)?;
    let at = recorder::rect_of(&source, |i| screens[i], |hwnd| {
        Ok((recorder::window_origin(hwnd).ok_or_else(|| t("error.recorder-no-source"))?, recorder::window_size(hwnd)?))
    })?;
    let shown = app.get_webview_window("snap").filter(|window| window.is_visible().unwrap_or(false));
    if let (true, Some(window)) = (hide, &shown) {
        window.hide().map_err(text)?;
        // Time for the desktop to redraw without it.
        std::thread::sleep(Duration::from_millis(200));
    }
    let (width, height, rgba) = match source {
        Source::Monitor(index) => recorder::grab(monitors[index], cursor)?,
        Source::Window(hwnd) => recorder::grab(Window::from_raw_hwnd(hwnd as _), cursor)?,
        Source::Region(index, rect) => {
            let (w, h, rgba) = recorder::grab(monitors[index], cursor)?;
            crop(&rgba, (w, h), rect)?
        }
    };
    let png = recorder::encode_png(width, height, png::ColorType::Rgba, &rgba)?;
    Ok(json!({
        "png": base64::engine::general_purpose::STANDARD.encode(png), "width": width, "height": height, "x": at["x"], "y": at["y"],
        "monitor": options["monitor"], "hidden": hide && shown.is_some(),
    }))
}

fn ocr(png: Option<String>, path: Option<String>) -> Result<Value> {
    use windows::core::Interface;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode, ExifOrientationMode};
    use windows::Media::Ocr::OcrEngine;
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Storage::FileAccessMode;
    use windows::Storage::Streams::{FileRandomAccessStream, IRandomAccessStream, InMemoryRandomAccessStream};
    // With no OCR language among the user's Windows languages there is no engine.
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| t("error.snap-no-ocr"))?;
    let stream: IRandomAccessStream = match (png, path) {
        (Some(png), None) => {
            let memory = InMemoryRandomAccessStream::new().map_err(text)?;
            let buffer = CryptographicBuffer::CreateFromByteArray(&png_bytes(&png)?).map_err(text)?;
            memory.WriteAsync(&buffer).and_then(|write| write.join()).map_err(text)?;
            memory.Seek(0).map_err(text)?;
            memory.cast().map_err(text)?
        }
        (None, Some(path)) => {
            let file = saved(&root()?, &path)?;
            FileRandomAccessStream::OpenAsync(&recorder::winrt_path(&file).map_err(text)?, FileAccessMode::Read).and_then(|open| open.join()).map_err(text)?
        }
        _ => return Err(invalid()),
    };
    let decoder = BitmapDecoder::CreateAsync(&stream).and_then(|decode| decode.join()).map_err(text)?;
    let (width, height, scale) = fit((decoder.PixelWidth().map_err(text)?, decoder.PixelHeight().map_err(text)?), OcrEngine::MaxImageDimension().map_err(text)?);
    let transform = BitmapTransform::new().map_err(text)?;
    transform.SetScaledWidth(width).map_err(text)?;
    transform.SetScaledHeight(height).map_err(text)?;
    let bitmap = decoder
        .GetSoftwareBitmapTransformedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied, &transform, ExifOrientationMode::IgnoreExifOrientation, ColorManagementMode::DoNotColorManage)
        .and_then(|bitmap| bitmap.join())
        .map_err(text)?;
    let lines = engine.RecognizeAsync(&bitmap).and_then(|read| read.join()).and_then(|result| result.Lines()).map_err(text)?;
    let mut read = Vec::new();
    for i in 0..lines.Size().map_err(text)? {
        let line = lines.GetAt(i).map_err(text)?;
        let words = line.Words().map_err(text)?;
        let mut boxes = Vec::new();
        for j in 0..words.Size().map_err(text)? {
            let word = words.GetAt(j).map_err(text)?;
            let r = word.BoundingRect().map_err(text)?;
            boxes.push((word.Text().map_err(text)?.to_string(), [r.X, r.Y, r.Width, r.Height]));
        }
        read.push((line.Text().map_err(text)?.to_string(), boxes));
    }
    Ok(shape(&read, scale))
}

// Deck Snap's window to the front; with `capture`, a capture right away (the global hotkey's path).
#[tauri::command]
pub async fn snap_open(app: AppHandle, capture: Option<bool>) -> Value {
    let opened = if capture == Some(true) { start(&app) } else { rec_windows::open_tool(&app, "snap", true).map(drop) };
    reply(opened.map(|()| json!({ "ok": true })).map_err(text))
}

#[derive(Deserialize)]
pub struct Size {
    width: f64,
    height: f64,
}

// Places the Snap window, then shows and focuses it: over a whole screen (`rect`, physical pixels) to pick from a frozen
// capture, or at a view's size (`size`, logical pixels), centered.
#[tauri::command]
pub fn snap_view(window: WebviewWindow, rect: Option<Rect>, size: Option<Size>) -> Value {
    reply((|| {
        if window.label() != "snap" {
            return Err(invalid());
        }
        match (rect, size) {
            (Some(rect), None) if rect.w > 0 && rect.h > 0 => {
                window.unmaximize().map_err(text)?;
                window.set_resizable(false).map_err(text)?;
                // No shadow and no rounded corners: the frozen screen runs to the monitor's edges.
                window.set_shadow(false).map_err(text)?;
                window.set_always_on_top(true).map_err(text)?;
                // The position first: arriving on a screen with another scale resizes the window.
                window.set_position(PhysicalPosition::new(rect.x, rect.y)).map_err(text)?;
                window.set_size(PhysicalSize::new(rect.w, rect.h)).map_err(text)?;
            }
            (None, Some(Size { width, height })) if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 => {
                window.set_always_on_top(false).map_err(text)?;
                window.set_shadow(true).map_err(text)?;
                window.set_resizable(true).map_err(text)?;
                window.set_size(LogicalSize::new(width, height)).map_err(text)?;
                window.center().map_err(text)?;
            }
            _ => return Err(invalid()),
        }
        window.show().map_err(text)?;
        window.unminimize().map_err(text)?;
        window.set_focus().map_err(text)?;
        Ok(json!({ "ok": true }))
    })())
}

// One image: {kind: "monitor" | "window" | "region", monitor, hwnd, rect, cursor, hide}, read like Deck Rec's options;
// without `monitor`, the screen under the pointer. `hide` takes the Snap window out of the picture first.
// Answers {png (base64), width, height, x, y, monitor, hidden}: x and y place the image on the desktop, in physical pixels.
#[tauri::command]
pub async fn snap_capture(app: AppHandle, options: Value) -> Value {
    recorder::blocking(move || capture(&app, options)).await
}

// The windows a click can pick, from the top down, with their screen rectangles. Minimized windows, windows on other
// desktops and the Snap window itself are left out.
#[tauri::command]
pub async fn snap_windows(app: AppHandle) -> Value {
    let own = app.get_webview_window("snap").and_then(|window| window.hwnd().ok()).map(|hwnd| hwnd.0 as isize);
    recorder::blocking(move || {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        let windows: Vec<Value> = Window::enumerate().map_err(text)?.into_iter().filter_map(|window| {
            let hwnd = window.as_raw_hwnd() as isize;
            let title = window.title().ok().filter(|title| !title.trim().is_empty() && Some(hwnd) != own)?;
            let mut cloaked = 0u32;
            let _ = unsafe { DwmGetWindowAttribute(HWND(hwnd as _), DWMWA_CLOAKED, &mut cloaked as *mut u32 as _, 4) };
            if cloaked != 0 || unsafe { IsIconic(HWND(hwnd as _)) }.as_bool() {
                return None;
            }
            let r = recorder::window_rect(hwnd).filter(|r| r.right > r.left && r.bottom > r.top)?;
            Some(json!({ "hwnd": hwnd, "title": title, "process": window.process_name().unwrap_or_default(), "x": r.left, "y": r.top, "w": r.right - r.left, "h": r.bottom - r.top }))
        }).collect();
        Ok(json!({ "windows": windows }))
    }).await
}

// Writes an image (base64 PNG) to the Snap folder under a new name, or over `path`, one it saved before.
// Answers {path, folder, bytes}.
#[tauri::command]
pub async fn snap_save(png: String, path: Option<String>) -> Value {
    recorder::blocking(move || {
        let bytes = png_bytes(&png)?;
        let folder = root()?;
        fs::create_dir_all(&folder).map_err(text)?;
        let file = match path {
            Some(path) => owned(&folder, &path)?,
            None => folder.join(file_name(now(), |name| folder.join(name).exists())),
        };
        let part = file.with_extension("png.part");
        fs::write(&part, &bytes).map_err(text)?;
        fs::rename(&part, &file).map_err(text)?;
        Ok(json!({ "path": file, "folder": folder, "bytes": bytes.len() }))
    }).await
}

#[tauri::command]
pub async fn snap_folder() -> Value {
    recorder::blocking(|| Ok(json!({ "folder": root()? }))).await
}

#[tauri::command]
pub async fn snap_set_folder(folder: String) -> Value {
    recorder::blocking(move || Ok(json!({ "folder": recorder::save_folder(&config()?, &folder)? }))).await
}

// Shows a saved image in Explorer; without `path`, opens the Snap folder.
#[tauri::command]
pub async fn snap_reveal(app: AppHandle, path: Option<String>) -> Value {
    recorder::blocking(move || {
        let folder = root()?;
        match path {
            Some(path) => app.opener().reveal_item_in_dir(saved(&folder, &path)?).map_err(text)?,
            None => {
                fs::create_dir_all(&folder).map_err(text)?;
                app.opener().open_path(folder.to_string_lossy(), None::<&str>).map_err(text)?;
            }
        }
        Ok(json!({ "ok": true }))
    }).await
}

// The text in an image: base64 `png`, or `path`, an image in the Snap folder. Read in the first of the user's Windows
// languages that has OCR. Answers {lines: [{text, x, y, w, h, words: [{text, x, y, w, h}]}], text}, in the image's pixels.
#[tauri::command]
pub async fn snap_ocr(png: Option<String>, path: Option<String>) -> Value {
    recorder::blocking(move || ocr(png, path)).await
}

// The global hotkey (Alt+Shift+S, or `combo` like "Ctrl+Alt+S" from Settings > Shortcuts) while Deck Snap is on in
// Settings; on answers {failed} with the keys another app holds. A combo Windows cannot register is an error and
// changes nothing. The renderer keeps the combo and sends it again at each start.
#[tauri::command]
pub async fn snap_hotkey(app: AppHandle, on: bool, combo: Option<String>) -> Value {
    reply(set_hotkey(app, on, combo))
}

fn set_hotkey(app: AppHandle, on: bool, combo: Option<String>) -> Result<Value> {
    if let Some(combo) = combo {
        let parsed = rec_windows::parse_combo(&combo).ok_or_else(|| t("snap.hotkey.unsupported"))?;
        let changed = HOTKEY.custom.lock().unwrap().replace(parsed) != Some(parsed);
        // The running hotkey thread registered the old keys; stopping it makes the next start take the new ones.
        if changed {
            rec_windows::hotkeys(app.clone(), false, &HOTKEY).map_err(text)?;
        }
    }
    rec_windows::hotkeys(app, on, &HOTKEY).map_err(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_inside_the_image_only() {
        // 4x3, each pixel's bytes are its index.
        let rgba: Vec<u8> = (0..12u8).flat_map(|i| [i; 4]).collect();
        let (w, h, part) = crop(&rgba, (4, 3), [1, 1, 2, 2]).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(part, [5, 6, 9, 10].iter().flat_map(|&i| [i; 4]).collect::<Vec<u8>>());
        assert_eq!(crop(&rgba, (4, 3), [0, 0, 4, 3]).unwrap().2, rgba);
        for rect in [[3, 0, 2, 1], [0, 2, 1, 2], [0, 0, 0, 1], [u32::MAX, 0, 2, 1]] {
            assert!(crop(&rgba, (4, 3), rect).is_err(), "{rect:?}");
        }
        assert!(crop(&rgba[..40], (4, 3), [0, 0, 1, 1]).is_err());
    }

    #[test]
    fn finds_the_screen_under_the_pointer() {
        let screens = [((0, 0), (1920, 1080)), ((1920, 0), (2560, 1440)), ((-1280, 200), (1280, 1024))];
        assert_eq!(monitor_at((10, 10), &screens), 0);
        assert_eq!(monitor_at((1920, 0), &screens), 1);
        assert_eq!(monitor_at((1919, 1079), &screens), 0);
        assert_eq!(monitor_at((-1, 500), &screens), 2);
        assert_eq!(monitor_at((-1, 100), &screens), 0);
        assert_eq!(monitor_at((5000, 5000), &screens), 0);
    }

    #[test]
    fn names_files_by_minute_without_overwriting() {
        let time = [2026, 12, 5, 14, 2];
        assert_eq!(file_name(time, |_| false), "snap-2026-12-05-1402.png");
        let taken = ["snap-2026-12-05-1402.png", "snap-2026-12-05-1402-2.png"];
        assert_eq!(file_name(time, |name| taken.contains(&name)), "snap-2026-12-05-1402-3.png");
    }

    #[test]
    fn accepts_only_pngs_directly_in_the_folder() {
        let folder = Path::new(r"C:\Users\Ada\Pictures\Deck Snap");
        assert_eq!(owned(folder, r"C:\Users\Ada\Pictures\Deck Snap\snap-1.png").unwrap(), folder.join("snap-1.png"));
        assert!(owned(folder, r"C:\Users\Ada\Pictures\Deck Snap\Shot.PNG").is_ok());
        for path in [
            r"C:\Users\Ada\Pictures\Deck Snap\notes.txt",
            r"C:\Users\Ada\Pictures\Deck Snap\sub\snap-1.png",
            r"C:\Users\Ada\Pictures\Deck Snap\..\snap-1.png",
            r"C:\Users\Ada\Pictures\snap-1.png",
            r"C:\Users\Ada\Pictures\Deck Snap",
            "snap-1.png",
            "",
        ] {
            assert!(owned(folder, path).is_err(), "{path}");
        }
    }

    #[test]
    fn takes_only_png_images() {
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let png = [PNG, b"rest"].concat();
        assert_eq!(png_bytes(&encode(&png)).unwrap(), png);
        assert!(png_bytes(&encode(b"GIF89a")).is_err());
        assert!(png_bytes("not base64!").is_err());
    }

    #[test]
    fn fits_images_to_the_ocr_limit() {
        assert_eq!(fit((1920, 1080), 10_000), (1920, 1080, 1.0));
        assert_eq!(fit((1920, 1080), 0), (1920, 1080, 1.0));
        let (w, h, scale) = fit((7680, 4320), 3840);
        assert_eq!((w, h), (3840, 2160));
        assert!((scale - 0.5).abs() < 1e-9);
        assert_eq!(fit((9000, 2), 3000).1, 1);
    }

    #[test]
    fn shapes_ocr_lines_in_image_pixels() {
        let lines = vec![
            ("Run build".to_owned(), vec![("Run".to_owned(), [10.0, 5.0, 12.0, 6.0]), ("build".to_owned(), [25.0, 4.5, 20.0, 7.0])]),
            ("  ".to_owned(), vec![]),
            ("24".to_owned(), vec![("24".to_owned(), [1.2, 30.0, 4.6, 8.0])]),
        ];
        let read = shape(&lines, 0.5);
        assert_eq!(read["text"], "Run build\n24");
        let first = &read["lines"][0];
        assert_eq!([&first["x"], &first["y"], &first["w"], &first["h"]], [20, 9, 70, 14]);
        assert_eq!(first["words"][1], json!({ "text": "build", "x": 50, "y": 9, "w": 40, "h": 14 }));
        assert_eq!(read["lines"][1]["text"], "24");
        assert_eq!(read["lines"].as_array().unwrap().len(), 2);
        assert_eq!(shape(&[], 1.0), json!({ "lines": [], "text": "" }));
    }

    #[test]
    fn hotkey_is_alt_shift_s() {
        assert_eq!(HOTKEY.modifiers, HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0));
        assert_eq!(HOTKEY.keys.iter().map(|(key, action)| (key.0, *action)).collect::<Vec<_>>(), [(u16::from(b'S'), "capture")]);
    }
}
