// Screen recording into Videos\Frugal Deck (or the folder chosen in settings): an MP4, the microphone as a WAV, and key frames a chat can read.
use base64::Engine;
use nnnoiseless::DenoiseState;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::encoder::{AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder, VideoSettingsSubType};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, GraphicsCaptureItemType, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

type Result<T> = std::result::Result<T, String>;
type Queue = Arc<Mutex<VecDeque<f32>>>;
// A finished key frame for the writer thread: file, size, RGB, and the thumbnail to write with the first one.
type Job = (PathBuf, u32, u32, Vec<u8>, Option<(u32, u32, Vec<u8>)>);
const RATE: u64 = 48_000;
const AAC_BITRATE: u32 = 192_000;
const AUDIO_TRACKS: [&str; 2] = ["mic.wav", "system.wav"];
const AAC_PARTS: [&str; 2] = ["mic-audio.mp4", "system-audio.mp4"];
const MAX_KEY_FRAMES: usize = 120;
const MAX_CHAT_FRAMES: usize = 20;
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
// Live transcribers still running after their recording stopped, by recording folder.
static LIVE: Mutex<Vec<(PathBuf, JoinHandle<()>)>> = Mutex::new(Vec::new());
type Segment = (u64, u64, String);
// The WAVs are 16 kHz mono 16-bit: 16 samples per millisecond.
const SAMPLES_PER_MS: usize = 16;
const LIVE_SPAN_MS: usize = 30_000;
const LIVE_LOOKBACK_MS: usize = 5_000;
const LIVE_WINDOW_MS: usize = 100;

fn t(key: &str) -> String { crate::i18n::t(key, &[]) }
fn text(e: impl std::fmt::Display) -> String { e.to_string() }
fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }

struct Session {
    id: String,
    started: u64,
    kind: &'static str,
    mic: bool,
    system: bool,
    shared: Arc<Shared>,
    // None while the session is being stopped.
    parts: Option<Parts>,
}

struct Parts {
    control: CaptureControl<Recorder, String>,
    threads: Vec<JoinHandle<()>>,
    writer: JoinHandle<()>,
}

struct Shared {
    app: AppHandle,
    folder: PathBuf,
    origin: Instant,
    // The first frame: video, audio and key frame times count from it.
    video_start: OnceLock<Instant>,
    stop: AtomicBool,
    ended: AtomicBool,
    // The mix thread finished the WAV files.
    audio_done: AtomicBool,
    // Milliseconds since origin of the last mouse press, plus one; 0 for none.
    click: AtomicU64,
    encoder: Mutex<Option<Encoders>>,
    frames: Mutex<Vec<KeyFrame>>,
    writer: Mutex<Option<mpsc::Sender<Job>>>,
    pointer: Mutex<Pointer>,
    levels: u32,
    game: bool,
    pause: Mutex<Pause>,
    meter: Arc<Meter>,
}

// Milliseconds since Shared::origin. The last span is open (no end) while paused.
#[derive(Default)]
struct Pause {
    spans: Vec<(u64, Option<u64>)>,
}

impl Pause {
    fn paused(&self) -> bool { matches!(self.spans.last(), Some((_, None))) }

    // True when the state changed.
    fn set(&mut self, paused: bool, now: u64) -> bool {
        if paused == self.paused() { return false; }
        if paused { self.spans.push((now, None)); } else if let Some(last) = self.spans.last_mut() { last.1 = Some(now); }
        true
    }

    // Paused milliseconds inside from..to.
    fn excluded(&self, from: u64, to: u64) -> u64 {
        self.spans.iter().map(|&(a, b)| b.unwrap_or(to).min(to).saturating_sub(a.max(from))).sum()
    }

    // The finished spans as (start, end) in milliseconds from `start` on.
    fn since(&self, start: u64) -> Vec<(u64, u64)> {
        self.spans.iter().filter_map(|&(a, b)| Some((a.max(start) - start, b?.saturating_sub(start)))).filter(|(a, b)| b > a).collect()
    }
}

// A time that counts the pauses (milliseconds from the first frame) as video time.
fn unpause(ms: u64, spans: &[(u64, u64)]) -> u64 {
    ms - spans.iter().map(|&(a, b)| b.min(ms).saturating_sub(a)).sum::<u64>()
}

// The QPC clock uses the same 100 ns units as frame timestamps after scaling.
fn capture_timestamp() -> Result<i64> {
    let (mut ticks, mut frequency) = (0, 0);
    unsafe {
        QueryPerformanceFrequency(&mut frequency).map_err(text)?;
        QueryPerformanceCounter(&mut ticks).map_err(text)?;
    }
    Ok((i128::from(ticks) * 10_000_000 / i128::from(frequency)) as i64)
}

// The encoder's frame time (100 ns) without the paused time, kept after the last frame's.
fn video_timestamp(raw: i64, start: i64, paused_ms: u64, last: Option<i64>) -> i64 {
    let ts = raw.max(start) - paused_ms as i64 * 10_000;
    last.map_or(ts, |l| ts.max(l + 1))
}

// Recording time without pauses, 0 before the first frame.
fn active_ms(shared: &Shared) -> u64 {
    let Some(start) = shared.video_start.get() else { return 0 };
    let (from, now) = (start.duration_since(shared.origin).as_millis() as u64, shared.origin.elapsed().as_millis() as u64);
    now.saturating_sub(from) - shared.pause.lock().unwrap().excluded(from, now)
}

// Peak levels 0..1 since the last report, and mute flags: index 0 is the microphone, 1 the computer's sound.
#[derive(Default)]
struct Meter {
    peak: [AtomicU32; 2],
    muted: [AtomicBool; 2],
    stop: AtomicBool,
}

impl Meter {
    // Positive floats order like their bits.
    fn put(&self, source: usize, peak: f32) { self.peak[source].fetch_max(peak.to_bits(), Ordering::Relaxed); }
}

// The peak after gain and mute of everything queued, which is dropped.
fn drain_peak(queue: &Queue, gain: f32, muted: bool) -> f32 {
    let mut queue = queue.lock().unwrap();
    let peak = if muted { 0.0 } else { queue.iter().fold(0.0f32, |m, s| m.max(s.abs() * gain)).min(1.0) };
    queue.clear();
    peak
}

const DENOISE_FRAME: usize = DenoiseState::FRAME_SIZE;
const _: () = assert!(RATE == 48_000 && DENOISE_FRAME == 480);

struct Denoise {
    channels: [Box<DenoiseState<'static>>; 2],
    pending_system: [f32; DENOISE_FRAME * 2],
    pending_muted: bool,
    primed: bool,
}

impl Denoise {
    fn new() -> Self {
        Self { channels: std::array::from_fn(|_| DenoiseState::new()), pending_system: [0.0; DENOISE_FRAME * 2], pending_muted: false, primed: false }
    }

    // RNNoise's overlap-add returns the preceding 10 ms. Delay system audio by
    // the same amount, discard the priming output, and flush with silence at EOF.
    fn process(&mut self, mic: &mut [f32], system: &mut [f32], muted: bool) -> usize {
        assert_eq!(mic.len(), system.len());
        assert_eq!(mic.len() % (DENOISE_FRAME * 2), 0);
        let skip = if self.primed || mic.is_empty() { 0 } else { DENOISE_FRAME * 2 };
        for (mic, system) in mic.chunks_exact_mut(DENOISE_FRAME * 2).zip(system.chunks_exact_mut(DENOISE_FRAME * 2)) {
            for (channel, state) in self.channels.iter_mut().enumerate() {
                let input: [f32; DENOISE_FRAME] = std::array::from_fn(|i| (mic[2 * i + channel] * 32768.0).clamp(-32768.0, 32767.0));
                let mut output = [0.0; DENOISE_FRAME];
                state.process_frame(&mut output, &input);
                for (pair, sample) in mic.chunks_exact_mut(2).zip(output) {
                    pair[channel] = if self.pending_muted { 0.0 } else { sample / 32768.0 };
                }
            }
            system.swap_with_slice(&mut self.pending_system);
            self.pending_muted = muted;
            self.primed = true;
        }
        skip
    }
}

// Silence the mic below a level, with a hold and release.
struct Gate {
    envelope: f32,
    gain: f32,
    hold: u32,
}

const GATE_LEVEL: f32 = 0.02;
const GATE_HOLD: u32 = RATE as u32 / 5;

impl Gate {
    fn new() -> Self { Self { envelope: 0.0, gain: 0.0, hold: 0 } }

    // Stereo f32 in place: opens at once on sound, stays open 200 ms, then fades out.
    fn process(&mut self, stereo: &mut [f32]) {
        for pair in stereo.chunks_exact_mut(2) {
            let level = pair[0].abs().max(pair[1].abs());
            self.envelope = if level > self.envelope { level } else { self.envelope * 0.999 };
            if self.envelope >= GATE_LEVEL { self.hold = GATE_HOLD; } else { self.hold = self.hold.saturating_sub(1); }
            let (target, speed) = if self.hold > 0 { (1.0, 0.05) } else { (0.0, 0.0005) };
            self.gain += (target - self.gain) * speed;
            pair[0] *= self.gain;
            pair[1] *= self.gain;
        }
    }
}

const RING_MS: u64 = 450;

fn ring_age(at: u64, press: u64) -> Option<f32> {
    at.checked_sub(press).filter(|&age| age < RING_MS).map(|age| age as f32 / RING_MS as f32)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Press {
    button: &'static str,
    at: (i32, i32),
    ms: u64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
struct ClickEvent {
    ms: u64,
    button: &'static str,
    x: i32,
    y: i32,
    up_ms: u64,
    up_x: i32,
    up_y: i32,
    // The capture's screen top-left at the press.
    #[serde(skip)]
    origin: (i32, i32),
}

// Screen physical pixels, milliseconds since Shared::origin.
#[derive(Default)]
struct Pointer {
    pos: (i32, i32),
    // The capture's screen top-left, updated per frame.
    origin: (i32, i32),
    press: Option<Press>,
    recent: Vec<Press>,
    events: Vec<ClickEvent>,
    // The last press, release, or tick with a button held.
    active: Option<u64>,
}

impl Pointer {
    // True on a new press.
    fn update(&mut self, button: Option<&'static str>, now: u64) -> bool {
        let (x, y) = self.pos;
        if button.is_some() || self.press.is_some() { self.active = Some(now); }
        match (self.press, button) {
            (None, Some(button)) => {
                let press = Press { button, at: (x, y), ms: now };
                self.press = Some(press);
                self.recent.retain(|p| now.saturating_sub(p.ms) < RING_MS);
                self.recent.push(press);
                self.events.push(ClickEvent { ms: now, button, x, y, up_ms: now, up_x: x, up_y: y, origin: self.origin });
                true
            }
            (Some(_), None) => {
                self.press = None;
                if let Some(e) = self.events.last_mut() { (e.up_ms, e.up_x, e.up_y) = (now, x, y); }
                false
            }
            _ => false,
        }
    }
}

// Into video time and target pixels.
fn click_events(events: &[ClickEvent], start: u64, levels: u32) -> Vec<ClickEvent> {
    events.iter().map(|e| {
        let ((ox, oy), at) = (e.origin, |v: i32, o: i32| (v - o) >> levels);
        ClickEvent { ms: e.ms.saturating_sub(start), up_ms: e.up_ms.saturating_sub(start), x: at(e.x, ox), y: at(e.y, oy), up_x: at(e.up_x, ox), up_y: at(e.up_y, oy), ..e.clone() }
    }).collect()
}

fn color(button: &str) -> [u8; 3] { if button == "right" { [96, 165, 250] } else { [245, 184, 61] } }

// Drawing on a BGRA image with rows bottom to top, at top-down (x, y).
fn blend(bgra: &mut [u8], (w, h): (usize, usize), x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x as usize >= w || y as usize >= h { return; }
    let i = ((h - 1 - y as usize) * w + x as usize) * 4;
    for (p, v) in bgra[i..i + 3].iter_mut().zip([rgb[2], rgb[1], rgb[0]]) {
        *p = (f32::from(*p) * (1.0 - alpha) + f32::from(v) * alpha).round() as u8;
    }
}

fn ring(bgra: &mut [u8], size: (usize, usize), (cx, cy): (i32, i32), radius: f32, width: f32, rgb: [u8; 3], alpha: f32) {
    let r = (radius + width).ceil() as i32;
    for dy in -r..=r {
        for dx in -r..=r {
            if ((dx as f32).hypot(dy as f32) - radius).abs() <= width / 2.0 { blend(bgra, size, cx + dx, cy + dy, rgb, alpha); }
        }
    }
}

fn rect(bgra: &mut [u8], size: (usize, usize), a: (i32, i32), b: (i32, i32), width: i32, rgb: [u8; 3], outline: f32, fill: f32) {
    let (x0, x1, y0, y1) = (a.0.min(b.0), a.0.max(b.0), a.1.min(b.1), a.1.max(b.1));
    for y in y0.max(0)..=y1.min(size.1 as i32 - 1) {
        for x in x0.max(0)..=x1.min(size.0 as i32 - 1) {
            let edge = x - x0 < width || x1 - x < width || y - y0 < width || y1 - y < width;
            blend(bgra, size, x, y, rgb, if edge { outline } else { fill });
        }
    }
}

fn smooth(value: f32, target: f32, dt: f32, tau: f32) -> f32 { value + (target - value) * (1.0 - (-dt / tau).exp()) }

// The crop's center on one axis, keeping a size/z crop inside the frame.
fn clamp_center(center: f32, size: f32, z: f32) -> f32 { let half = size / z / 2.0; center.clamp(half, size - half) }

// Bilinear: the (w/z x h/z) crop around a top-down center, stretched over the whole bottom-to-top image.
// Separable, with 8-bit fixed-point weights: each source row is stretched across once, then output rows blend two stretched rows.
fn zoom_frame(src: &[u8], out: &mut [u8], (w, h): (usize, usize), z: f32, (cx, cy): (f32, f32)) {
    let (left, top) = (cx - w as f32 / z / 2.0, cy - h as f32 / z / 2.0);
    let axis = |start: f32, o: usize, n: usize| {
        let s = (start + (o as f32 + 0.5) / z - 0.5).clamp(0.0, (n - 1) as f32);
        (s as usize, (s as usize + 1).min(n - 1), (s.fract() * 256.0).round() as u16)
    };
    let columns: Vec<_> = (0..w).map(|ox| { let (x0, x1, fx) = axis(left, ox, w); (x0 * 4, x1 * 4, fx) }).collect();
    let stretch = |y: usize, line: &mut [u8]| {
        let s = &src[(h - 1 - y) * w * 4..(h - y) * w * 4];
        for (px, &(a, b, fx)) in line.chunks_exact_mut(4).zip(&columns) {
            let (p, q) = (&s[a..a + 4], &s[b..b + 4]);
            for i in 0..4 { px[i] = ((u16::from(p[i]) * (256 - fx) + u16::from(q[i]) * fx + 128) >> 8) as u8; }
        }
    };
    let bands = thread::available_parallelism().map_or(1, |n| n.get().min(2));
    let band = h.div_ceil(bands);
    let blend_rows = |first: usize, lines: &mut [u8]| {
        // The two stretched source rows the current output row sits between.
        let (mut upper, mut lower) = ((usize::MAX, vec![0u8; w * 4]), (usize::MAX, vec![0u8; w * 4]));
        for (r, line) in lines.chunks_exact_mut(w * 4).enumerate().rev() {
            let (y0, y1, fy) = axis(top, h - 1 - first - r, h);
            if lower.0 == y0 { std::mem::swap(&mut upper, &mut lower); }
            if upper.0 != y0 { stretch(y0, &mut upper.1); upper.0 = y0; }
            if lower.0 != y1 { stretch(y1, &mut lower.1); lower.0 = y1; }
            for ((o, &a), &b) in line.iter_mut().zip(&upper.1).zip(&lower.1) { *o = ((u16::from(a) * (256 - fy) + u16::from(b) * fy + 128) >> 8) as u8; }
        }
    };
    thread::scope(|s| for (i, lines) in out.chunks_mut(band * w * 4).enumerate() { s.spawn(move || blend_rows(i * band, lines)); });
}

struct Zoom {
    z: f32,
    center: (f32, f32),
    last: Option<u64>,
    copy: Vec<u8>,
}

pub(crate) fn monitor_origin(monitor: &Monitor) -> (i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(HMONITOR(monitor.as_raw_hmonitor()), &mut info) };
    (info.rcMonitor.left, info.rcMonitor.top)
}

// The window as it shows on screen, without its invisible resize border.
pub(crate) fn window_rect(hwnd: isize) -> Option<windows::Win32::Foundation::RECT> {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe { DwmGetWindowAttribute(HWND(hwnd as _), DWMWA_EXTENDED_FRAME_BOUNDS, &mut rect as *mut _ as _, size_of_val(&rect) as u32) }.ok()?;
    Some(rect)
}

pub(crate) fn window_origin(hwnd: isize) -> Option<(i32, i32)> {
    window_rect(hwnd).map(|rect| (rect.left, rect.top))
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct KeyFrame {
    ms: u64,
    reason: String,
    file: String,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Source {
    Monitor(usize),
    Window(isize),
    Region(usize, [u32; 4]),
}

#[derive(Debug, PartialEq)]
struct Options {
    source: Source,
    mic: bool,
    mic_device: Option<String>,
    system: bool,
    fps: u32,
    height: u32,
    clicks: bool,
    zoom: bool,
    game: bool,
    app: Option<u32>,
    mic_gain: f32,
    system_gain: f32,
    cursor: bool,
    noise: bool,
    tracks: bool,
}

// What the audio threads need, from a recording's or a level monitor's options.
#[derive(Debug, PartialEq)]
struct Audio {
    mic: bool,
    mic_device: Option<String>,
    system: bool,
    app: Option<u32>,
    mic_gain: f32,
    system_gain: f32,
}

fn parse_audio(options: &Value, mic: bool, system: bool) -> Result<Audio> {
    let invalid = || t("error.invalid-request");
    let app = match &options["app"] {
        Value::Null => None,
        pid => Some(pid.as_u64().filter(|&p| p > 0).and_then(|p| u32::try_from(p).ok()).ok_or_else(invalid)?),
    };
    let gain = |key: &str| match &options[key] {
        Value::Null => Ok(1.0),
        value => value.as_f64().filter(|g| [1.0, 1.5, 2.0, 2.5, 3.0].contains(g)).map(|g| g as f32).ok_or_else(invalid),
    };
    let (mic_gain, system_gain) = (gain("micGain")?, gain("systemGain")?);
    let mic_device = match &options["micDevice"] {
        Value::Null => None,
        Value::String(id) if !id.is_empty() => Some(id.clone()),
        _ => return Err(invalid()),
    };
    Ok(Audio { mic, mic_device, system, app: app.filter(|_| system), mic_gain, system_gain })
}

fn parse_options(options: &Value, monitors: &[(u32, u32)], window_exists: impl Fn(isize) -> bool) -> Result<Options> {
    let invalid = || t("error.invalid-request");
    let (fps, height, game) = quality(options)?;
    let (Some(mic), Some(system)) = (options["mic"].as_bool(), options["system"].as_bool()) else { return Err(invalid()) };
    let (clicks, zoom, noise, tracks) = (flag(options, "clicks")?, flag(options, "zoom")?, flag(options, "noise")?, flag(options, "tracks")?);
    let cursor = match &options["cursor"] { Value::Null => true, Value::Bool(on) => *on, _ => return Err(invalid()) };
    let Audio { app, mic_gain, system_gain, mic_device, .. } = parse_audio(options, mic, system)?;
    let source = parse_source(options, monitors, window_exists)?;
    Ok(Options { source, mic, mic_device, system, fps, height, clicks: clicks && !game, zoom: zoom && !game, game, app, mic_gain, system_gain, cursor, noise, tracks })
}

fn flag(options: &Value, key: &str) -> Result<bool> {
    match &options[key] {
        Value::Null => Ok(false),
        Value::Bool(on) => Ok(*on),
        _ => Err(t("error.invalid-request")),
    }
}

fn quality(options: &Value) -> Result<(u32, u32, bool)> {
    let invalid = || t("error.invalid-request");
    let fps = options["fps"].as_u64().filter(|f| matches!(f, 30 | 60)).ok_or_else(invalid)? as u32;
    let height = options["height"].as_u64().filter(|h| matches!(h, 720 | 1080 | 1440 | 2160)).ok_or_else(invalid)? as u32;
    let game = flag(options, "game")?;
    Ok((if game { 60 } else { fps }, height, game))
}

// The kind, monitor, hwnd and rect keys.
pub(crate) fn parse_source(options: &Value, monitors: &[(u32, u32)], window_exists: impl Fn(isize) -> bool) -> Result<Source> {
    let invalid = || t("error.invalid-request");
    let monitor = || -> Result<(usize, (u32, u32))> {
        let index = options["monitor"].as_u64().ok_or_else(invalid)? as usize;
        monitors.get(index).map(|&size| (index, size)).ok_or_else(|| t("error.recorder-no-source"))
    };
    Ok(match options["kind"].as_str() {
        Some("monitor") => Source::Monitor(monitor()?.0),
        Some("window") => {
            let hwnd = options["hwnd"].as_i64().filter(|&h| h != 0).ok_or_else(invalid)? as isize;
            if !window_exists(hwnd) { return Err(t("error.recorder-no-source")); }
            Source::Window(hwnd)
        }
        Some("region") => {
            let (index, (width, height)) = monitor()?;
            let [x, y, w, h] = ["x", "y", "width", "height"].map(|key| options["rect"][key].as_u64().and_then(|v| u32::try_from(v).ok()));
            let (Some(x), Some(y), Some(w), Some(h)) = (x, y, w, h) else { return Err(invalid()) };
            if w < 16 || h < 16 || u64::from(x) + u64::from(w) > u64::from(width) || u64::from(y) + u64::from(h) > u64::from(height) {
                return Err(invalid());
            }
            Source::Region(index, [x, y, w, h])
        }
        _ => return Err(invalid()),
    })
}

// GPU mipmaps halve the size per level: the smallest level k at or under the height limit, as (k, width, height), all even.
fn target_size(width: u32, height: u32, limit: u32) -> (u32, u32, u32) {
    let (width, height) = (width & !1, height & !1);
    let k = (0..31).find(|&k| height >> k <= limit).unwrap_or(0);
    (k, (width >> k) & !1, (height >> k) & !1)
}

// About 0.125 bits per pixel, with a floor for small sources and extra bandwidth in game mode.
fn video_bitrate(width: u32, height: u32, fps: u32, game: bool) -> u32 {
    ((u64::from(width) * u64::from(height) * u64::from(fps) / 8).max(1_000_000) * if game { 2 } else { 1 })
        .min(u64::from(u32::MAX)) as u32
}

fn recording_seconds(bytes: u64, video: u32, sources: u32, separate: bool) -> u64 {
    let wav = 16_000 * 16 * sources;
    let aac = AAC_BITRATE * (u32::from(sources > 0) + if separate { 2 * sources } else { 0 });
    // The separate AAC files and their MP4 copies both need space during finalization.
    (u128::from(bytes) * 8 / u128::from(u64::from(video) + u64::from(wav + aac))) as u64
}

fn free_bytes(folder: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    // The default output folder may not exist until the first recording.
    for path in folder.ancestors() {
        match fs::metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(text(error)),
            Ok(meta) if !meta.is_dir() => return Err(t("error.invalid-request")),
            Ok(_) => {}
        }
        let folder = path.join("");
        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0;
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None) }.map_err(text)?;
        return Ok(available);
    }
    Err(t("error.no-user-folder"))
}

// A settings file of the Deck's own, in ~/.frugal-deck.
pub(crate) fn deck_file(name: &str) -> Option<PathBuf> { Some(PathBuf::from(std::env::var_os("USERPROFILE")?).join(".frugal-deck").join(name)) }

fn config_file() -> Option<PathBuf> { deck_file("recorder.json") }

// The folder saved in the recorder settings file, if it is absolute.
pub(crate) fn saved_folder(file: &Path) -> Option<PathBuf> {
    let saved: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    Some(PathBuf::from(saved["folder"].as_str()?)).filter(|p| p.is_absolute())
}

// Only an absolute path; created when missing. Saved with the file's other settings.
pub(crate) fn save_folder(file: &Path, folder: &str) -> Result<PathBuf> {
    let folder = PathBuf::from(folder.trim());
    if !folder.is_absolute() || folder.components().any(|c| c == Component::ParentDir) { return Err(t("error.invalid-request")); }
    fs::create_dir_all(&folder).map_err(text)?;
    if !folder.is_dir() { return Err(t("error.invalid-request")); }
    let mut saved: Value = fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    saved["folder"] = json!(folder);
    if let Some(dir) = file.parent() { fs::create_dir_all(dir).map_err(text)?; }
    let part = file.with_extension("json.part");
    fs::write(&part, saved.to_string()).map_err(text)?;
    fs::rename(&part, file).map_err(text)?;
    Ok(folder)
}

// A Windows library folder (Videos, Pictures), created when missing.
pub(crate) fn known_folder(id: &windows::core::GUID) -> Result<PathBuf> {
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_CREATE};
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_CREATE, None).map_err(text)?;
        let folder = path.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as _));
        Ok(PathBuf::from(folder.map_err(text)?))
    }
}

fn root() -> Result<PathBuf> {
    if let Some(folder) = config_file().and_then(|file| saved_folder(&file)) { return Ok(folder); }
    Ok(known_folder(&windows::Win32::UI::Shell::FOLDERID_Videos)?.join("Frugal Deck"))
}

// Ids come from the renderer: only a folder directly under the root.
fn folder_of(root: &Path, id: &str) -> Result<PathBuf> {
    let mut parts = Path::new(id).components();
    let single = matches!((parts.next(), parts.next()), (Some(Component::Normal(name)), None) if name == id);
    let folder = root.join(id);
    if single && !id.contains(['/', '\\', ':']) && folder.is_dir() { Ok(folder) } else { Err(t("error.recorder-not-found")) }
}

fn local_id() -> String {
    let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond)
}

fn clock(ms: u64) -> String { format!("{}:{:02}", ms / 60000, ms / 1000 % 60) }

fn select_frames(frames: &[KeyFrame]) -> Vec<usize> {
    let even = |list: Vec<usize>, n: usize| -> Vec<usize> {
        if list.len() <= n { list } else { (0..n).map(|i| list[i * list.len() / n]).collect() }
    };
    if frames.len() <= MAX_CHAT_FRAMES { return (0..frames.len()).collect(); }
    let (events, intervals): (Vec<usize>, Vec<usize>) = (0..frames.len()).partition(|&i| frames[i].reason != "interval");
    let mut chosen = if events.len() >= MAX_CHAT_FRAMES { even(events, MAX_CHAT_FRAMES) } else {
        let rest = MAX_CHAT_FRAMES - events.len();
        events.into_iter().chain(even(intervals, rest)).collect()
    };
    chosen.sort_by_key(|&i| (frames[i].ms, i));
    chosen
}

fn file_name(file: &str) -> &str { Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file) }

// "User says" and "Audio says" lines, in time order.
fn said_lines(speech: &[(u64, u64, String)], audio: &[(u64, u64, String)]) -> Vec<(u64, String)> {
    let mut lines: Vec<(u64, String)> = [("User", speech), ("Audio", audio)].into_iter()
        .flat_map(|(who, list)| list.iter().map(move |(start, end, said)| (*start, format!("[{}-{}] {who} says: {said}", clock(*start), clock(*end)))))
        .collect();
    lines.sort_by_key(|(ms, _)| *ms);
    lines
}

#[cfg(test)]
fn timeline(recorded: &str, duration: u64, frames: &[&KeyFrame], speech: &[(u64, u64, String)], audio: &[(u64, u64, String)], links: &str) -> String {
    timeline_with_notes(recorded, duration, frames, speech, audio, &[], links)
}

// With the notes the user wrote while recording, as "User note" lines at their times.
fn timeline_with_notes(recorded: &str, duration: u64, frames: &[&KeyFrame], speech: &[(u64, u64, String)], audio: &[(u64, u64, String)], notes: &[Note], links: &str) -> String {
    let mut out = format!("# Screen recording\n\nRecorded {recorded}, {} long. The attached images are its key frames, in this order. \"User says\" lines are the user's microphone and \"Audio says\" lines are the computer's sound.{}\n\n{links}", clock(duration),
        if notes.is_empty() { "" } else { " \"User note\" lines are notes the user typed while recording." });
    if speech.is_empty() && audio.is_empty() { out.push_str("No speech transcript.\n"); }
    let mut events: Vec<(u64, String)> = frames.iter().enumerate()
        .map(|(n, f)| (f.ms, format!("[{}] Image {} ({}): {}", clock(f.ms), n + 1, f.reason, file_name(&f.file)))).collect();
    events.extend(said_lines(speech, audio));
    events.extend(notes.iter().map(|n| (n.ms, format!("[{}] User note: {}", clock(n.ms), n.text.replace(['\r', '\n'], " ")))));
    events.sort_by_key(|(ms, _)| *ms);
    for (_, line) in events { out.push_str(&line); out.push('\n'); }
    out
}

// Mic speech transcribed elsewhere, in epoch ms, into video time.
fn voice_segments(segments: &Value, video_start: u64) -> Result<Vec<(u64, u64, String)>> {
    let invalid = || t("error.invalid-request");
    let list = segments.as_array().filter(|l| l.len() <= 5000).ok_or_else(invalid)?;
    list.iter().map(|s| {
        let (Some(start), Some(end), Some(said)) = (s["start"].as_u64(), s["end"].as_u64(), s["text"].as_str()) else { return Err(invalid()) };
        if start > end || said.trim().is_empty() || said.chars().count() > 4000 { return Err(invalid()); }
        Ok((start.saturating_sub(video_start), end.saturating_sub(video_start), said.trim().to_owned()))
    }).collect()
}

// Phrases read off Claude Code's prompt box may start with what a failed clear left of the phrase before: the shared start, cut at a word, goes.
// A phrase that is only that leftover goes too. Shorter shared starts are speech, not leftovers.
fn without_echo(segments: Vec<Segment>) -> Vec<Segment> {
    let mut before = String::new();
    let mut clean = Vec::with_capacity(segments.len());
    for (start, end, said) in segments {
        let shared = before.chars().zip(said.chars()).take_while(|(a, b)| a == b).count();
        let kept = if shared < 40 { said.as_str() }
            else if shared == said.chars().count() { "" }
            else { let cut = said.char_indices().nth(shared).map_or(said.len(), |(i, _)| i); if said[cut..].starts_with(' ') { &said[cut..] } else { said[..cut].rfind(' ').map_or(said.as_str(), |i| &said[i..]) } };
        if !kept.trim().is_empty() { clean.push((start, end, kept.trim().to_owned())); }
        before = said;
    }
    clean
}

// 16 kHz mono 16-bit PCM, what whisper-cli reads.
fn wav_header(data: u32) -> Vec<u8> {
    [b"RIFF".as_slice(), &(36 + data).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &1u16.to_le_bytes(),
        &16000u32.to_le_bytes(), &32000u32.to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &data.to_le_bytes()].concat()
}

fn key_reason(first: bool, click: bool, since_last: u64, difference: f64) -> Option<&'static str> {
    if first { Some("start") }
    else if click { Some("click") }
    else if since_last >= 1000 && difference > 10.0 { Some("change") }
    else if since_last >= 10_000 { Some("interval") }
    else { None }
}

// 32x18 mean grays of a BGRA image.
fn signature(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let (mut sum, mut count) = (vec![0u32; 32 * 18], vec![0u32; 32 * 18]);
    for y in (0..height).step_by(4) {
        for x in (0..width).step_by(4) {
            let (p, cell) = (&bgra[(y * width + x) * 4..], y * 18 / height * 32 + x * 32 / width);
            sum[cell] += (u32::from(p[2]) * 299 + u32::from(p[1]) * 587 + u32::from(p[0]) * 114) / 1000;
            count[cell] += 1;
        }
    }
    sum.iter().zip(&count).map(|(s, n)| (s / n.max(&1)) as u8).collect()
}

fn difference(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.len().max(1) as f64
}

// Nearest-neighbour RGB copy of a bottom-to-top BGRA image, at most `max` wide.
fn downscale(bgra: &[u8], width: usize, height: usize, max: usize) -> (u32, u32, Vec<u8>) {
    let (w, h) = if width <= max { (width, height) } else { (max, (height * max / width).max(1)) };
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = height - 1 - y * height / h;
        for x in 0..w {
            let p = &bgra[(row * width + x * width / w) * 4..];
            out.extend_from_slice(&[p[2], p[1], p[0]]);
        }
    }
    (w as u32, h as u32, out)
}

pub(crate) fn encode_png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().map_err(text)?.write_image_data(data).map_err(text)?;
    Ok(out)
}

struct Gpu {
    work: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    clear: ID3D11RenderTargetView,
    staging: ID3D11Texture2D,
}

// Created and used only on the capture thread.
unsafe impl Send for Gpu {}

impl Gpu {
    fn new(device: &ID3D11Device, size: (u32, u32), levels: u32, target: (u32, u32)) -> windows::core::Result<Self> {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: levels + 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
        };
        let (mut work, mut view, mut clear, mut staging) = (None, None, None, None);
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut work))?;
            let work = work.as_ref().unwrap();
            device.CreateShaderResourceView(work, None, Some(&mut view))?;
            device.CreateRenderTargetView(work, None, Some(&mut clear))?;
            desc = D3D11_TEXTURE2D_DESC { Width: target.0, Height: target.1, MipLevels: 1, Usage: D3D11_USAGE_STAGING, BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        }
        Ok(Self { work: work.unwrap(), view: view.unwrap(), clear: clear.unwrap(), staging: staging.unwrap() })
    }
}

#[derive(Default)]
struct Keys {
    saved: usize,
    last_check: u64,
    last_saved: u64,
    click: u64,
    signature: Vec<u8>,
}

struct Recorder {
    shared: Arc<Shared>,
    crop: (u32, u32),
    size: (u32, u32),
    levels: u32,
    target: (u32, u32),
    gpu: Option<Gpu>,
    // The target-size frame, BGRA rows bottom to top as the encoder takes them.
    buffer: Vec<u8>,
    clean: Vec<u8>,
    has_overlay: bool,
    keys: Keys,
    clicks: bool,
    game: bool,
    window: Option<isize>,
    // The capture's screen top-left.
    origin: (i32, i32),
    zoom: Option<Zoom>,
    frame_ticks: i64,
    first_timestamp: Option<i64>,
    last_timestamp: Option<i64>,
}

impl Recorder {
    fn frame(&mut self, frame: &mut Frame) -> Result<()> {
        let ((ww, wh), (tw, th), (x, y)) = (self.size, self.target, self.crop);
        // A window that changes size keeps the encoder's size: the top-left part that fits, the rest black.
        let (w, h) = (frame.width().saturating_sub(x).min(ww), frame.height().saturating_sub(y).min(wh));
        let mut timestamp = {
            let pause = self.shared.pause.lock().unwrap();
            // Frames are dropped while paused; the zoom restarts its clock after it.
            if pause.paused() {
                if let Some(zoom) = self.zoom.as_mut() { zoom.last = None; }
                return Ok(());
            }
            if w == 0 || h == 0 { return Ok(()); }
            let raw = frame.timestamp().map_err(text)?.Duration;
            // A static window's first frame can carry a timestamp from before capture.
            let start = match self.first_timestamp { Some(first) => first, None => capture_timestamp()? };
            let now = Instant::now();
            let from = self.shared.video_start.get_or_init(|| now).duration_since(self.shared.origin).as_millis() as u64;
            let paused = pause.excluded(from, now.duration_since(self.shared.origin).as_millis() as u64);
            video_timestamp(raw, start, paused, self.last_timestamp)
        };
        let now = self.shared.origin.elapsed().as_millis() as u64;
        if let Some(mut last) = self.last_timestamp {
            // The encoder can extend a sample by the gap before it.
            while timestamp - last > 2 * self.frame_ticks {
                last += (timestamp - last) / 2;
                let at = now.saturating_sub(((timestamp - last) / 10_000) as u64);
                self.send_video(last, at)?;
            }
            // Leave room for rounding to a whole output frame.
            timestamp = timestamp.min(last + ((timestamp - last + self.frame_ticks / 3) / 2).max(1));
        }
        if self.gpu.is_none() { self.gpu = Some(Gpu::new(frame.device(), self.size, self.levels, self.target).map_err(text)?); }
        let gpu = self.gpu.as_ref().unwrap();
        let row = tw as usize * 4;
        let pixels = if self.clicks || self.zoom.is_some() { &mut self.clean } else { &mut self.buffer };
        pixels.resize(row * th as usize, 0);
        // frugal: send_frame_buffer copies every frame through the CPU; encoding the GPU surface directly is the upgrade.
        unsafe {
            let context = frame.device_context();
            if (w, h) != (ww, wh) { context.ClearRenderTargetView(&gpu.clear, &[0.0, 0.0, 0.0, 1.0]); }
            context.CopySubresourceRegion(&gpu.work, 0, 0, 0, 0, frame.as_raw_texture(), 0, Some(&D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 }));
            if self.levels > 0 { context.GenerateMips(&gpu.view); }
            context.CopySubresourceRegion(&gpu.staging, 0, 0, 0, 0, &gpu.work, self.levels, Some(&D3D11_BOX { left: 0, top: 0, front: 0, right: tw, bottom: th, back: 1 }));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&gpu.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(text)?;
            let pitch = mapped.RowPitch as usize;
            let mapped = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (th as usize - 1) + row);
            for (r, out) in pixels.chunks_exact_mut(row).rev().enumerate() { out.copy_from_slice(&mapped[r * pitch..r * pitch + row]); }
            context.Unmap(&gpu.staging, 0);
        }
        self.send_video(timestamp, now)?;
        self.key_frame();
        Ok(())
    }

    fn send_video(&mut self, timestamp: i64, now: u64) -> Result<()> {
        if !self.clean.is_empty() {
            self.buffer.clone_from(&self.clean);
            self.overlay(now);
        } else if !self.game {
            if let Some(origin) = self.window.and_then(window_origin) {
                self.origin = origin;
                self.shared.pointer.lock().unwrap().origin = origin;
            }
        }
        if let Some(encoder) = self.shared.encoder.lock().unwrap().as_mut() {
            encoder.main.send_frame_buffer(&self.buffer, timestamp).map_err(text)?;
            self.first_timestamp.get_or_insert(timestamp);
            self.last_timestamp = Some(timestamp);
        }
        Ok(())
    }

    fn hold_video(&mut self, end_ms: u64, min_gap: i64) -> Result<()> {
        let (Some(first), Some(last)) = (self.first_timestamp, self.last_timestamp) else { return Ok(()) };
        let gap = first + end_ms as i64 * 10_000 - last;
        // A held sample at the midpoint extends to the end of the gap.
        if gap > min_gap {
            let now = self.shared.origin.elapsed().as_millis() as u64;
            self.send_video(last + gap / 2, now.saturating_sub((gap / 2 / 10_000) as u64))?;
        }
        Ok(())
    }

    fn animating(&self, now: u64) -> bool {
        let pointer = self.shared.pointer.lock().unwrap();
        self.has_overlay
            || self.clicks && (pointer.press.is_some() || pointer.recent.iter().any(|p| ring_age(now, p.ms).is_some()))
            || self.zoom.is_some() && pointer.active.is_some_and(|at| now.saturating_sub(at) < 3000)
    }

    // Click highlights, then the zoom, so highlights zoom with the content.
    fn overlay(&mut self, now: u64) {
        if let Some(origin) = self.window.and_then(window_origin) { self.origin = origin; }
        self.has_overlay = false;
        let (pos, press, recent, active) = {
            let mut pointer = self.shared.pointer.lock().unwrap();
            pointer.origin = self.origin;
            (pointer.pos, pointer.press, pointer.recent.clone(), pointer.active)
        };
        let (origin, levels, size) = (self.origin, self.levels, (self.target.0 as usize, self.target.1 as usize));
        let target = |(x, y): (i32, i32)| ((x - origin.0) >> levels, (y - origin.1) >> levels);
        if self.clicks {
            let width = (2 >> levels).max(1);
            for (p, t) in recent.iter().filter_map(|p| ring_age(now, p.ms).map(|age| (p, age))) {
                self.has_overlay = true;
                ring(&mut self.buffer, size, target(p.at), ((12.0 + 14.0 * t) / (1 << levels) as f32).max(8.0), width as f32, color(p.button), 0.9 * (1.0 - t));
            }
            let dragged = |p: &Press| (pos.0 - p.at.0).pow(2) + (pos.1 - p.at.1).pow(2) > 64;
            if let Some(p) = press.filter(|p| p.ms <= now && dragged(p)) {
                self.has_overlay = true;
                rect(&mut self.buffer, size, target(p.at), target(pos), width, color(p.button), 0.9, 0.15);
            }
        }
        let Some(zoom) = self.zoom.as_mut() else { return };
        // frugal: upscaling the target-size frame loses detail; cropping the full-resolution work texture on the GPU is the upgrade.
        let dt = zoom.last.map_or(0.0, |last| now.saturating_sub(last) as f32 / 1000.0);
        zoom.last = Some(zoom.last.map_or(now, |last| now.max(last)));
        let goal = if active.is_some_and(|a| now.saturating_sub(a) < 3000) { 2.0 } else { 1.0 };
        zoom.z = smooth(zoom.z, goal, dt, 0.25).clamp(1.0, 2.0);
        let (px, py) = target(pos);
        let (w, h) = (size.0 as f32, size.1 as f32);
        zoom.center = (clamp_center(smooth(zoom.center.0, px as f32, dt, 0.2), w, zoom.z), clamp_center(smooth(zoom.center.1, py as f32, dt, 0.2), h, zoom.z));
        if zoom.z > 1.01 {
            self.has_overlay = true;
            zoom.copy.resize(self.buffer.len(), 0);
            zoom_frame(&self.buffer, &mut zoom.copy, size, zoom.z, zoom.center);
            std::mem::swap(&mut self.buffer, &mut zoom.copy);
        }
    }

    fn key_frame(&mut self) {
        let (shared, keys) = (&self.shared, &mut self.keys);
        let now = shared.origin.elapsed().as_millis() as u64;
        // Past the first frames a long recording keeps one every 10 s at most, so key frames cover its end too.
        let spaced = keys.saved < MAX_KEY_FRAMES || now >= keys.last_saved + 10_000;
        if keys.saved >= MAX_KEY_FRAMES * 5 || !spaced || (self.game && keys.saved > 0) || (keys.saved > 0 && now < keys.last_check + 500) { return; }
        keys.last_check = now;
        let (tw, th) = (self.target.0 as usize, self.target.1 as usize);
        let signature = signature(&self.buffer, tw, th);
        let click = shared.click.load(Ordering::Relaxed);
        let click_due = click != keys.click && now >= click - 1 + 250;
        let Some(reason) = key_reason(keys.saved == 0, click_due, now - keys.last_saved, difference(&signature, &keys.signature)) else { return };
        if click_due { keys.click = click; }
        let ms = active_ms(shared);
        let file = format!("frames/{ms:08}.png");
        let (w, h, rgb) = downscale(&self.buffer, tw, th, 1280);
        let thumb = (keys.saved == 0).then(|| downscale(&self.buffer, tw, th, 320));
        if let Some(writer) = shared.writer.lock().unwrap().as_ref() {
            let _ = writer.send((shared.folder.join("frames").join(format!("{ms:08}.png")), w, h, rgb, thumb));
        }
        shared.frames.lock().unwrap().push(KeyFrame { ms, reason: reason.into(), file });
        keys.saved += 1;
        keys.last_saved = now;
        keys.signature = signature;
    }
}

impl GraphicsCaptureApiHandler for Recorder {
    type Flags = Self;
    type Error = String;

    fn new(ctx: Context<Self>) -> Result<Self> { Ok(ctx.flags) }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _: InternalCaptureControl) -> Result<()> {
        self.frame(frame).inspect_err(|error| {
            crate::debug_log!("recorder", "Recording failed: {error}");
            ended(&self.shared);
        })
    }

    fn on_closed(&mut self) -> Result<()> {
        ended(&self.shared);
        Ok(())
    }
}

// The source closed or failed: stop on another thread, since stopping joins the capture thread.
fn ended(shared: &Arc<Shared>) {
    if shared.ended.swap(true, Ordering::Relaxed) { return; }
    let shared = shared.clone();
    thread::spawn(move || {
        if let Some(result) = stop(Some(&shared)) {
            let (id, duration) = match result {
                Ok(item) => (item["id"].clone(), item["duration"].as_u64().unwrap_or(0)),
                Err(error) => { crate::debug_log!("recorder", "Stopping failed: {error}"); (Value::Null, 0) }
            };
            let _ = shared.app.emit("recorder:state", [json!({"recording": false, "started": null, "closed": true, "id": id})]);
            emit_state(&shared.app, "stopped", duration, &shared.folder);
        }
    });
}

fn emit_state(app: &AppHandle, state: &str, ms: u64, folder: &Path) {
    let id = folder.file_name().and_then(|n| n.to_str());
    let _ = app.emit("recorder-state", json!({"state": state, "ms": ms, "id": id}));
}

struct Snapshot(mpsc::Sender<Result<(u32, u32, Vec<u8>)>>);

impl GraphicsCaptureApiHandler for Snapshot {
    type Flags = mpsc::Sender<Result<(u32, u32, Vec<u8>)>>;
    type Error = String;

    fn new(ctx: Context<Self::Flags>) -> Result<Self> { Ok(Self(ctx.flags)) }

    fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<()> {
        let (width, height) = (frame.width(), frame.height());
        let pixels = frame.buffer().map_err(text).map(|buffer| buffer.as_nopadding_buffer(&mut Vec::new()).to_vec());
        let _ = self.0.send(pixels.map(|p| (width, height, p)));
        control.stop();
        Ok(())
    }
}

// Polls at least every 15 ms; ticks once per frame interval.
fn watch_clicks(shared: &Shared, every: Duration, mut tick: impl FnMut(u64)) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY, VK_LBUTTON, VK_RBUTTON};
    let down = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0;
    let mut next = Instant::now();
    while !shared.stop.load(Ordering::Relaxed) {
        let paused = shared.pause.lock().unwrap().paused();
        let button = if paused { None } else if down(VK_LBUTTON) { Some("left") } else if down(VK_RBUTTON) { Some("right") } else { None };
        let now = shared.origin.elapsed().as_millis() as u64;
        let mut pos = windows::Win32::Foundation::POINT::default();
        let mut pointer = shared.pointer.lock().unwrap();
        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pos) }.is_ok() { pointer.pos = (pos.x, pos.y); }
        if pointer.update(button, now) { shared.click.store(now + 1, Ordering::Relaxed); }
        drop(pointer);
        if Instant::now() >= next {
            if !paused { tick(now); }
            // Behind by more than a frame (slow tick, pause): restart the cadence instead of catching up.
            let at = Instant::now();
            next = if next + every > at { next + every } else { at + every };
        }
        thread::sleep(next.saturating_duration_since(Instant::now()).min(Duration::from_millis(15)));
    }
}

fn format() -> wasapi::WaveFormat { wasapi::WaveFormat::new(32, 32, wasapi::SampleType::Float, RATE as usize, 2, None) }

// One process tree's output; process loopback takes only event-driven shared mode.
fn app_loopback(pid: u32) -> std::result::Result<wasapi::AudioClient, wasapi::WasapiError> {
    let mut client = wasapi::AudioClient::new_application_loopback_client(pid, true)?;
    client.initialize_client(&format(), wasapi::Direction::Capture, wasapi::StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
    Ok(client)
}

// The microphone, the default output in loopback, or one app's output, as 48 kHz stereo f32.
fn record_audio(stop: &AtomicBool, queue: &Queue, device: Option<String>, loopback: bool, app: Option<u32>) {
    let result = (|| -> std::result::Result<(), Box<dyn std::error::Error>> {
        wasapi::initialize_mta().ok()?;
        let (client, event) = match app {
            Some(pid) => { let client = app_loopback(pid)?; let event = client.set_get_eventhandle()?; (client, Some(event)) }
            None => {
                let enumerator = wasapi::DeviceEnumerator::new()?;
                let device = match device {
                    Some(id) => enumerator.get_device(&id)?,
                    None => enumerator.get_default_device(if loopback { wasapi::Direction::Render } else { wasapi::Direction::Capture })?,
                };
                let mut client = device.get_iaudioclient()?;
                client.initialize_client(&format(), wasapi::Direction::Capture, wasapi::StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 2_000_000 }, None)?;
                (client, None)
            }
        };
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        let mut bytes = VecDeque::new();
        while !stop.load(Ordering::Relaxed) {
            match &event {
                Some(event) => {
                    if event.wait_for_event(100).is_err() { continue; }
                    while capture.get_next_packet_size()?.unwrap_or(0) > 0 { capture.read_from_device_to_deque(&mut bytes)?; }
                }
                None => {
                    thread::sleep(Duration::from_millis(10));
                    capture.read_from_device_to_deque(&mut bytes)?;
                }
            }
            let mut queue = queue.lock().unwrap();
            while bytes.len() >= 4 {
                let sample: Vec<u8> = bytes.drain(..4).collect();
                queue.push_back(f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]));
            }
        }
        client.stop_stream()?;
        Ok(())
    })();
    if let Err(error) = result { crate::debug_log!("recorder", "Audio capture failed: {error}"); }
}

// An audio-only MediaStreamSource lets Windows encode each source without a
// second video encoder. The sample clock is the same as the mixed AAC stream.
struct AacEncoder {
    sender: Option<mpsc::Sender<Vec<u8>>>,
    worker: Option<JoinHandle<Result<()>>>,
}

// WinRT file APIs reject forward slashes and relative paths (0x800700A1).
pub(crate) fn winrt_path(path: &Path) -> io::Result<windows::core::HSTRING> {
    Ok(std::path::absolute(path)?.as_os_str().into())
}

impl AacEncoder {
    fn new(path: &Path) -> Result<Self> {
        use windows::Foundation::{TimeSpan, TypedEventHandler};
        use windows::Media::Core::{AudioStreamDescriptor, MediaStreamSample, MediaStreamSource, MediaStreamSourceSampleRequestedEventArgs};
        use windows::Media::MediaProperties::{AudioEncodingProperties, AudioEncodingQuality, MediaEncodingProfile};
        use windows::Media::Transcoding::MediaTranscoder;
        use windows::Security::Cryptography::CryptographicBuffer;
        use windows::Storage::{FileAccessMode, Streams::FileRandomAccessStream};
        use windows::System::Threading::{ThreadPool, WorkItemHandler};

        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let audio = Arc::new(Mutex::new((receiver, 0i64)));
        let pcm = AudioEncodingProperties::CreatePcm(RATE as u32, 2, 16).map_err(text)?;
        let descriptor = AudioStreamDescriptor::Create(&pcm).map_err(text)?;
        let source = MediaStreamSource::CreateFromDescriptor(&descriptor).map_err(text)?;
        source.SetBufferTime(Duration::from_millis(30).into()).map_err(text)?;
        source.SampleRequested(&TypedEventHandler::<MediaStreamSource, MediaStreamSourceSampleRequestedEventArgs>::new(move |_, args| {
            let Some(args) = args.as_ref() else { return Ok(()) };
            let request = args.Request()?;
            let deferral = request.GetDeferral()?;
            let audio = audio.clone();
            ThreadPool::RunAsync(&WorkItemHandler::new(move |_| {
                let result = (|| {
                    let mut audio = audio.lock().unwrap();
                    let Ok(bytes) = audio.0.recv() else { return request.SetSample(None) };
                    let ticks = |frames: i64| TimeSpan { Duration: frames * 10_000_000 / RATE as i64 };
                    let frames = (bytes.len() / 4) as i64;
                    let buffer = CryptographicBuffer::CreateFromByteArray(&bytes)?;
                    let sample = MediaStreamSample::CreateFromBuffer(&buffer, ticks(audio.1))?;
                    sample.SetDuration(ticks(frames))?;
                    audio.1 += frames;
                    request.SetSample(&sample)
                })();
                deferral.Complete().and(result)
            }))?;
            Ok(())
        })).map_err(text)?;

        let profile = MediaEncodingProfile::CreateM4a(AudioEncodingQuality::High).map_err(text)?;
        profile.SetAudio(&AudioEncodingProperties::CreateAac(RATE as u32, 2, AAC_BITRATE).map_err(text)?).map_err(text)?;
        File::create(path).map_err(text)?;
        let output = FileRandomAccessStream::OpenAsync(&winrt_path(path).map_err(text)?, FileAccessMode::ReadWrite)
            .and_then(|operation| operation.join()).map_err(text)?;
        let transcoder = MediaTranscoder::new().map_err(text)?;
        let prepared = transcoder.PrepareMediaStreamSourceTranscodeAsync(&source, &output, &profile)
            .and_then(|operation| operation.join()).map_err(text)?;
        if !prepared.CanTranscode().map_err(text)? {
            return Err(format!("AAC encoding unavailable: {:?}", prepared.FailureReason().map_err(text)?));
        }
        let worker = thread::spawn(move || {
            let result = prepared.TranscodeAsync().and_then(|action| action.join()).map_err(text);
            drop(source);
            result
        });
        Ok(Self { sender: Some(sender), worker: Some(worker) })
    }

    fn send(&mut self, pcm: Vec<u8>) -> Result<()> {
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            self.finish()?;
            return Err("AAC encoder stopped before recording ended".into());
        }
        self.sender.as_ref().unwrap().send(pcm).map_err(text)
    }

    fn finish(&mut self) -> Result<()> {
        drop(self.sender.take());
        self.worker.take().map_or(Ok(()), |worker| worker.join().map_err(|_| "AAC encoder thread failed".to_owned())?)
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) { let _ = self.finish(); }
}

// Removes the temporary audio parts however the recording ends.
struct AacParts(PathBuf);

impl Drop for AacParts {
    fn drop(&mut self) {
        for part in AAC_PARTS {
            if let Err(error) = fs::remove_file(self.0.join(part)) {
                if error.kind() != io::ErrorKind::NotFound { crate::debug_log!("recorder", "Could not remove audio part: {error}"); }
            }
        }
    }
}

struct Encoders {
    main: VideoEncoder,
    separate: [Option<AacEncoder>; 2],
    // Last, so the encoders close their files first.
    _parts: AacParts,
}

impl Encoders {
    fn new(folder: &Path, (width, height): (u32, u32), options: &Options) -> Result<Self> {
        let audio = AudioSettingsBuilder::default().bitrate(AAC_BITRATE);
        let main = VideoEncoder::new(
            VideoSettingsBuilder::new(width, height).sub_type(VideoSettingsSubType::H264).frame_rate(options.fps)
                .bitrate(video_bitrate(width, height, options.fps, options.game)),
            audio.disabled(!options.mic && !options.system), ContainerSettingsBuilder::default(), folder.join("recording.mp4"),
        ).map_err(text)?;
        let mut separate = [None, None];
        // The extra tracks are optional: if one fails, the mixed track and the WAVs still record.
        for (i, enabled) in [options.mic, options.system].into_iter().enumerate() {
            if options.tracks && enabled {
                separate[i] = AacEncoder::new(&folder.join(AAC_PARTS[i]))
                    .inspect_err(|error| crate::debug_log!("recorder", "Separate track unavailable: {error}")).ok();
            }
        }
        Ok(Self { main, separate, _parts: AacParts(folder.to_owned()) })
    }

    fn audio(&mut self, mic: &[f32], system: &[f32]) -> Result<()> {
        // frugal: hard clip on boost; a soft limiter is the upgrade.
        let encode = |sample: f32| ((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes();
        let mixed: Vec<u8> = mic.iter().zip(system).flat_map(|(a, b)| encode(a + b)).collect();
        self.main.send_audio_buffer(&mixed, 0).map_err(text)?;
        for (encoder, pcm) in self.separate.iter_mut().zip([mic, system]) {
            if let Some(Err(error)) = encoder.as_mut().map(|e| e.send(pcm.iter().copied().flat_map(encode).collect())) {
                crate::debug_log!("recorder", "Separate track failed: {error}");
                *encoder = None;
            }
        }
        Ok(())
    }

    fn finish(self, folder: &Path) -> Result<()> {
        let result = self.main.finish().map_err(text);
        let mut parts = Vec::new();
        for ((encoder, part), label) in self.separate.into_iter().zip(AAC_PARTS).zip(["Microphone", "System audio"]) {
            if let Some(mut encoder) = encoder {
                match encoder.finish() {
                    Ok(()) => parts.push((folder.join(part), label)),
                    Err(error) => crate::debug_log!("recorder", "Separate track failed: {error}"),
                }
            }
        }
        result?;
        if !parts.is_empty() {
            // A failed mux leaves the MP4 as it was, with its mixed track.
            if let Err(error) = mux_tracks(&folder.join("recording.mp4"), &parts) {
                crate::debug_log!("recorder", "Could not add the separate tracks: {error}");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Atom {
    kind: [u8; 4],
    start: u64,
    body: u64,
    end: u64,
}

fn invalid_mp4() -> io::Error { io::Error::new(io::ErrorKind::InvalidData, "Unexpected recorder MP4 layout") }

impl Atom {
    fn read(input: &mut (impl Read + Seek), end: u64) -> io::Result<Self> {
        fn take<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
            let mut bytes = [0; N];
            input.read_exact(&mut bytes)?;
            Ok(bytes)
        }
        let start = input.stream_position()?;
        let size = u32::from_be_bytes(take(input)?);
        let kind = take(input)?;
        let len = if size == 1 { u64::from_be_bytes(take(input)?) } else { u64::from(size) };
        let body = input.stream_position()?;
        // The seekable recorder files close every top-level atom with an explicit size.
        let end = start.checked_add(len).filter(|&stop| stop >= body && stop <= end).ok_or_else(invalid_mp4)?;
        Ok(Self { kind, start, body, end })
    }

    fn find(input: &mut (impl Read + Seek), kind: &[u8; 4], end: u64) -> io::Result<Self> {
        while input.stream_position()? < end {
            let atom = Self::read(input, end)?;
            if atom.kind == *kind { return Ok(atom); }
            input.seek(SeekFrom::Start(atom.end))?;
        }
        Err(invalid_mp4())
    }
}

fn child(data: &[u8], kind: &[u8; 4]) -> io::Result<Atom> {
    Atom::find(&mut Cursor::new(data), kind, data.len() as u64)
}

fn body(data: &[u8], atom: Atom) -> &[u8] { &data[atom.body as usize..atom.end as usize] }

fn atom_bytes(kind: &[u8; 4], data: &[u8]) -> io::Result<Vec<u8>> {
    let size = u32::try_from(data.len() + 8).map_err(|_| invalid_mp4())?;
    let mut bytes = Vec::with_capacity(size as usize);
    bytes.extend_from_slice(&size.to_be_bytes());
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(data);
    Ok(bytes)
}

fn mp4_number<const N: usize>(data: &[u8], at: usize) -> io::Result<[u8; N]> {
    data.get(at..at + N).and_then(|bytes| bytes.try_into().ok()).ok_or_else(invalid_mp4)
}

fn movie(file: &mut File) -> io::Result<(Atom, Vec<u8>)> {
    file.rewind()?;
    let len = file.metadata()?.len();
    let moov = Atom::find(file, b"moov", len)?;
    let mut data = Vec::new();
    file.take(moov.end - moov.body).read_to_end(&mut data)?;
    Ok((moov, data))
}

fn movie_scale(moov: &[u8]) -> io::Result<u32> {
    let header = body(moov, child(moov, b"mvhd")?);
    Ok(u32::from_be_bytes(mp4_number(header, if header.first() == Some(&1) { 20 } else { 12 })?))
}

// Move a track's chunk offsets with its mdat, widening to co64 for recordings over 4 GB.
fn relocate_chunks(data: &[u8], media: Atom, new_media: u64, parents: &[&[u8; 4]]) -> io::Result<Vec<u8>> {
    let mut output = Vec::with_capacity(data.len());
    let mut boxes = Cursor::new(data);
    while boxes.position() < data.len() as u64 {
        let atom = Atom::read(&mut boxes, data.len() as u64)?;
        let contents = body(data, atom);
        if parents.first().is_some_and(|kind| **kind == atom.kind) {
            let changed = relocate_chunks(contents, media, new_media, &parents[1..])?;
            output.extend(atom_bytes(&atom.kind, &changed)?);
        } else if parents.is_empty() && matches!(&atom.kind, b"stco" | b"co64") {
            let count = u32::from_be_bytes(mp4_number(contents, 4)?) as usize;
            let width = if atom.kind == *b"stco" { 4 } else { 8 };
            let chunks = contents.get(8..).filter(|b| b.len() / width == count && b.len() % width == 0).ok_or_else(invalid_mp4)?;
            let mut offsets = contents[..8].to_vec();
            for entry in chunks.chunks_exact(width) {
                let at = if width == 4 { u64::from(u32::from_be_bytes(entry.try_into().unwrap())) } else { u64::from_be_bytes(entry.try_into().unwrap()) };
                if !(media.body..media.end).contains(&at) { return Err(invalid_mp4()); }
                let at = new_media.checked_add(at - media.start).ok_or_else(invalid_mp4)?;
                offsets.extend_from_slice(&at.to_be_bytes());
            }
            output.extend(atom_bytes(b"co64", &offsets)?);
        } else {
            output.extend_from_slice(&data[atom.start as usize..atom.end as usize]);
        }
        boxes.set_position(atom.end);
    }
    Ok(output)
}

// The Windows MP4 encoder writes one audio stream per file. Append each AAC
// mdat and a new moov, leaving existing video and mixed chunk offsets in place.
fn mux_tracks(path: &Path, parts: &[(PathBuf, &str)]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().read(true).write(true).open(path)?;
    // Check that appending will leave the original box boundaries intact.
    let len = file.metadata()?.len();
    let mut end = 0;
    while end < len {
        file.seek(SeekFrom::Start(end))?;
        end = Atom::read(&mut file, len)?.end;
    }
    let (base, mut moov) = movie(&mut file)?;
    let scale = movie_scale(&moov)?;
    let mvhd = child(&moov, b"mvhd")?;
    let next_id = mvhd.end as usize - 4;
    let mut id = u32::from_be_bytes(mp4_number(&moov, next_id)?);
    let append = (|| {
        file.seek(SeekFrom::End(0))?;
        for (path, label) in parts {
            let mut part = File::open(path)?;
            let (_, metadata) = movie(&mut part)?;
            // The recorder's encoders use the same movie timescale for their edit lists and track duration.
            if movie_scale(&metadata)? != scale { return Err(invalid_mp4()); }
            let mut boxes = Cursor::new(&metadata);
            let (track, mdia, hdlr) = loop {
                let atom = Atom::find(&mut boxes, b"trak", metadata.len() as u64)?;
                let track = body(&metadata, atom);
                let mdia = child(track, b"mdia")?;
                let hdlr = child(body(track, mdia), b"hdlr")?;
                if mp4_number::<4>(body(body(track, mdia), hdlr), 8)? == *b"soun" { break (track, mdia, hdlr); }
                boxes.set_position(atom.end);
            };
            let mut track = track.to_vec();
            let tkhd = child(&track, b"tkhd")?.body as usize;
            let version = *track.get(tkhd).ok_or_else(invalid_mp4)?;
            let id_offset = tkhd + if version == 1 { 20 } else { 12 };
            track.get_mut(id_offset..id_offset + 4).ok_or_else(invalid_mp4)?.copy_from_slice(&id.to_be_bytes());
            // Keep the mixed audio enabled by default; players can select the other tracks.
            track[tkhd + 3] &= !1;
            // The handler name is carried in the track metadata. Preserve the box size.
            let name_start = (mdia.body + hdlr.body) as usize + 24;
            let name_end = (mdia.body + hdlr.end) as usize;
            if let Some(name) = track.get_mut(name_start..name_end).filter(|name| name.len() > label.len()) {
                name.fill(0);
                name[..label.len()].copy_from_slice(label.as_bytes());
            }
            id = id.checked_add(1).ok_or_else(invalid_mp4)?;
            part.rewind()?;
            let part_len = part.metadata()?.len();
            let media = Atom::find(&mut part, b"mdat", part_len)?;
            let track = relocate_chunks(&track, media, file.stream_position()?, &[b"mdia", b"minf", b"stbl"])?;
            moov.extend(atom_bytes(b"trak", &track)?);
            part.seek(SeekFrom::Start(media.start))?;
            let size = media.end - media.start;
            if io::copy(&mut part.take(size), &mut file)? != size { return Err(invalid_mp4()); }
        }
        moov[next_id..next_id + 4].copy_from_slice(&id.to_be_bytes());
        file.write_all(&atom_bytes(b"moov", &moov)?)?;
        file.sync_data()?;
        file.seek(SeekFrom::Start(base.start + 4))?;
        file.write_all(b"free")?;
        file.sync_data()
    })();
    if append.is_err() {
        // Keep the playable original if finalization fails.
        file.seek(SeekFrom::Start(base.start + 4))?;
        file.write_all(b"moov")?;
        file.set_len(len)?;
        file.sync_data()?;
    }
    append
}

// A 16 kHz mono WAV from 48 kHz stereo: pairs averaged, one sample per 3 kept; the header goes in at the end.
struct Wav {
    name: &'static str,
    out: Option<BufWriter<File>>,
    bytes: u32,
    sum: f32,
    count: u32,
}

impl Wav {
    fn create(folder: &Path, name: &'static str) -> Result<Self> {
        let mut out = BufWriter::new(File::create(folder.join(name)).map_err(text)?);
        out.write_all(&wav_header(0)).map_err(text)?;
        Ok(Self { name, out: Some(out), bytes: 0, sum: 0.0, count: 0 })
    }

    // Padded with silence to n stereo frames.
    fn push(&mut self, stereo: &[f32], n: usize) {
        let Some(out) = self.out.as_mut() else { return };
        let mut written = Ok(());
        for i in 0..n {
            let pair = stereo.get(i * 2..i * 2 + 2).unwrap_or(&[0.0, 0.0]);
            self.sum += (pair[0] + pair[1]) / 2.0;
            self.count += 1;
            if self.count == 3 {
                written = written.and_then(|_| out.write_all(&(((self.sum / 3.0).clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()));
                self.bytes += 2;
                (self.sum, self.count) = (0.0, 0);
            }
        }
        if let Err(error) = written { crate::debug_log!("recorder", "{} failed: {error}", self.name); self.out = None; }
    }

    fn finish(self) {
        let Some(out) = self.out else { return };
        let result = out.into_inner().map_err(text).and_then(|mut file| {
            file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(&wav_header(self.bytes))).map_err(text)
        });
        if let Err(error) = result { crate::debug_log!("recorder", "{} failed: {error}", self.name); }
    }
}

// The encoder's audio clock counts samples, including silence.
// Audio is dropped before the first frame and while paused, but still metered.
fn mix(shared: &Arc<Shared>, sources: Vec<(bool, f32, Queue)>, mut wavs: [Option<Wav>; 2], noise: bool, gate: bool) {
    let mut read = 0;
    let mut denoise = noise.then(Denoise::new);
    let mut gate = gate.then(Gate::new);
    let mut write = |mic: &mut [f32], system: &[f32]| -> Result<()> {
        if mic.is_empty() { return Ok(()); }
        if let Some(gate) = gate.as_mut() { gate.process(mic); }
        for (wav, pcm) in wavs.iter_mut().zip([&*mic, system]) {
            if let Some(wav) = wav { wav.push(pcm, pcm.len() / 2); }
        }
        if let Some(encoder) = shared.encoder.lock().unwrap().as_mut() {
            encoder.audio(mic, system)?;
        }
        Ok(())
    };
    let mixed: Result<()> = (|| {
        while !shared.stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(10));
            if shared.video_start.get().is_none() || shared.pause.lock().unwrap().paused() {
                for (is_mic, gain, queue) in &sources {
                    let source = usize::from(!is_mic);
                    shared.meter.put(source, drain_peak(queue, *gain, shared.meter.muted[source].load(Ordering::Relaxed)));
                }
                continue;
            }
            let mut n = (active_ms(shared) * RATE / 1000).saturating_sub(read) as usize;
            if noise { n -= n % DENOISE_FRAME; }
            if n == 0 { continue; }
            let [mut mic, mut system] = std::array::from_fn(|_| vec![0.0; n * 2]);
            let muted = shared.meter.muted.each_ref().map(|flag| flag.load(Ordering::Relaxed));
            for (is_mic, gain, queue) in &sources {
                let source = usize::from(!is_mic);
                let mut queue = queue.lock().unwrap();
                let excess = queue.len().saturating_sub((n + RATE as usize / 5) * 2);
                queue.drain(..excess);
                let take = queue.len().min(n * 2);
                let drained = queue.drain(..take);
                if !muted[source] {
                    let pcm = if *is_mic { &mut mic } else { &mut system };
                    for (out, sample) in pcm.iter_mut().zip(drained) { *out = sample * gain; }
                    shared.meter.put(source, pcm.iter().fold(0.0f32, |m, s| m.max(s.abs())).min(1.0));
                }
            }
            let skip = denoise.as_mut().map_or(0, |d| d.process(&mut mic, &mut system, muted[0]));
            write(&mut mic[skip..], &system[skip..])?;
            read += n as u64;
        }
        Ok(())
    })();
    if let Some(denoise) = denoise.as_mut().filter(|d| d.primed) {
        let (mut mic, mut system) = ([0.0; DENOISE_FRAME * 2], [0.0; DENOISE_FRAME * 2]);
        denoise.process(&mut mic, &mut system, true);
        if let Err(error) = write(&mut mic, &system) { crate::debug_log!("recorder", "Audio finalization failed: {error}"); }
    }
    if let Err(error) = mixed {
        crate::debug_log!("recorder", "Audio encoding failed: {error}");
        ended(shared);
    }
    wavs.into_iter().flatten().for_each(Wav::finish);
    shared.audio_done.store(true, Ordering::Relaxed);
}

// Reports the peaks about 10 times a second, then zeros once it is stopped.
fn emit_levels(app: &AppHandle, meter: &Meter, mut tick: impl FnMut()) {
    let report = |[mic, system]: [f32; 2]| { let _ = app.emit("recorder-levels", json!({"mic": mic, "system": system})); };
    while !meter.stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(100));
        if !meter.stop.load(Ordering::Relaxed) { tick(); }
        report([0, 1].map(|i| (f32::from_bits(meter.peak[i].swap(0, Ordering::Relaxed)) * 1000.0).round() / 1000.0));
    }
    report([0.0; 2]);
}

// Level monitoring without a recording: the same audio capture, nothing written.
static MONITOR: Mutex<Option<(Arc<Meter>, Vec<JoinHandle<()>>)>> = Mutex::new(None);

fn stop_monitor() {
    let Some((meter, threads)) = MONITOR.lock().unwrap().take() else { return };
    meter.stop.store(true, Ordering::Relaxed);
    threads.into_iter().for_each(|t| { let _ = t.join(); });
}

fn monitor(app: AppHandle, options: Option<Value>) -> Result<Value> {
    let _ = wasapi::initialize_mta();
    // The session lock is held so a recording cannot start in between; a recording meters itself.
    let session = SESSION.lock().unwrap();
    stop_monitor();
    let Some(options) = options.filter(|o| !o.is_null()) else { return Ok(json!({"ok": true, "monitoring": false})) };
    let flag = |key: &str| options[key].as_bool().unwrap_or(false);
    let audio = parse_audio(&options, flag("mic"), flag("system"))?;
    if session.is_some() { return Ok(json!({"ok": true, "monitoring": false})); }
    if let Some(id) = &audio.mic_device { wasapi::DeviceEnumerator::new().and_then(|e| e.get_device(id)).map_err(text)?; }
    if let Some(pid) = audio.app { app_loopback(pid).map_err(text)?; }
    let meter = Arc::new(Meter::default());
    let (mut threads, mut sources) = (Vec::new(), Vec::new());
    for (on, is_mic, gain) in [(audio.mic, true, audio.mic_gain), (audio.system, false, audio.system_gain)] {
        if !on { continue; }
        let queue = Queue::default();
        sources.push((usize::from(!is_mic), gain, queue.clone()));
        let (meter, device, app) = (meter.clone(), audio.mic_device.clone().filter(|_| is_mic), audio.app.filter(|_| !is_mic));
        threads.push(thread::spawn(move || record_audio(&meter.stop, &queue, device, !is_mic, app)));
    }
    let drain = meter.clone();
    threads.push(thread::spawn(move || while !drain.stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(30));
        for (source, gain, queue) in &sources { drain.put(*source, drain_peak(queue, *gain, false)); }
    }));
    let emitter = meter.clone();
    threads.push(thread::spawn(move || emit_levels(&app, &emitter, || {})));
    *MONITOR.lock().unwrap() = Some((meter, threads));
    Ok(json!({"ok": true, "monitoring": true}))
}

// Where to cut a span: the middle of the quietest 100 ms window in its last 5 s, as a sample index.
fn quiet_cut(samples: &[i16]) -> usize {
    let window = LIVE_WINDOW_MS * SAMPLES_PER_MS;
    if samples.len() < window { return samples.len(); }
    let from = samples.len().saturating_sub(LIVE_LOOKBACK_MS * SAMPLES_PER_MS);
    (from..=samples.len() - window).step_by(window / 2)
        .min_by_key(|&at| samples[at..at + window].iter().map(|&s| i64::from(s).pow(2)).sum::<i64>())
        .map_or(samples.len(), |at| at + window / 2)
}

// How many of the untranscribed samples (at most their first 35 s) to transcribe now; None to wait for more.
// A span is about 30 s and ends in a pause; with `last` the tail goes whole.
fn next_span(samples: &[i16], last: bool) -> Option<usize> {
    let span = LIVE_SPAN_MS * SAMPLES_PER_MS;
    if samples.len() < span { return (last && samples.len() >= 500 * SAMPLES_PER_MS).then_some(samples.len()); }
    if last && samples.len() <= span + LIVE_LOOKBACK_MS * SAMPLES_PER_MS { return Some(samples.len()); }
    Some(quiet_cut(&samples[..span]))
}

// A tail transcribed from `from` ms of the audio on, added to the segments before it: offset, ordered, without repeats.
fn join_live(live: &[Segment], tail: Vec<Segment>, from: u64) -> Vec<Segment> {
    let mut all = live.to_vec();
    for (start, end, said) in tail {
        let segment = (start + from, end + from, said);
        if !all.contains(&segment) { all.push(segment); }
    }
    all.sort_by_key(|s| s.0);
    all
}

// What a track's live transcription has so far, in video time: live-mic.json and live-system.json.
#[derive(Default)]
struct Live {
    upto_ms: u64,
    segments: Vec<Segment>,
}

fn live_file(track: &str) -> String { format!("live-{}.json", track.trim_end_matches(".wav")) }

fn read_live(folder: &Path, track: &str) -> Live {
    let Some(saved) = fs::read(folder.join(live_file(track))).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return Live::default() };
    let segments = saved["segments"].as_array().map(|list| list.iter().filter_map(|s| Some((s[0].as_u64()?, s[1].as_u64()?, s[2].as_str()?.to_owned()))).collect());
    Live { upto_ms: saved["upto_ms"].as_u64().unwrap_or(0), segments: segments.unwrap_or_default() }
}

fn save_live(folder: &Path, track: &str, live: &Live) -> Result<()> {
    let file = folder.join(live_file(track));
    let part = file.with_extension("json.part");
    fs::write(&part, json!({"upto_ms": live.upto_ms, "segments": live.segments}).to_string()).map_err(text)?;
    fs::rename(&part, &file).map_err(text)
}

// Up to `max` samples of a track's PCM from sample `from` on, as far as it has been written.
fn read_pcm(wav: &Path, from: u64, max: usize) -> Result<Vec<i16>> {
    let mut file = File::open(wav).map_err(text)?;
    let written = file.metadata().map_err(text)?.len().saturating_sub(44) / 2;
    let mut bytes = vec![0u8; written.saturating_sub(from).min(max as u64) as usize * 2];
    file.seek(SeekFrom::Start(44 + from * 2)).and_then(|_| file.read_exact(&mut bytes)).map_err(text)?;
    Ok(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect())
}

fn track_ms(wav: &Path) -> u64 { fs::metadata(wav).map_or(0, |m| m.len().saturating_sub(44) / 32) }

// Transcribes a track from where `live` stopped, a span at a time, saving after each. Progress is the audio time done.
// Without `last` it waits for 30 s of new audio; with it the tail goes too. True when it transcribed anything.
fn catch_up(app: &AppHandle, folder: &Path, track: &str, model: &str, language: &str, live: &mut Live, last: bool, background: bool, progress: &mut dyn FnMut(u64)) -> Result<bool> {
    let mut worked = false;
    loop {
        let samples = read_pcm(&folder.join(track), live.upto_ms * SAMPLES_PER_MS as u64, (LIVE_SPAN_MS + LIVE_LOOKBACK_MS) * SAMPLES_PER_MS)?;
        let Some(n) = next_span(&samples, last) else { return Ok(worked) };
        let chunk = folder.join(format!("chunk-{track}"));
        let bytes: Vec<u8> = samples[..n].iter().flat_map(|s| s.to_le_bytes()).collect();
        let found = fs::write(&chunk, [wav_header(bytes.len() as u32), bytes].concat()).map_err(text)
            .and_then(|_| crate::voice::transcribe_segments_with(app, &chunk, model, language, background));
        let _ = fs::remove_file(&chunk);
        live.segments = join_live(&live.segments, found?, live.upto_ms);
        live.upto_ms += (n / SAMPLES_PER_MS) as u64;
        save_live(folder, track, live)?;
        progress(live.upto_ms);
        worked = true;
    }
}

// Transcribes the tracks while recording, and the tails once it stops. Any error only ends it: for_chat picks up from the saved progress.
fn live_transcribe(shared: &Shared, model: &str, language: &str, tracks: &[&str]) {
    let result = (|| -> Result<()> {
        let mut states: Vec<Live> = tracks.iter().map(|_| Live::default()).collect();
        loop {
            let last = shared.stop.load(Ordering::Relaxed);
            if last {
                let waited = Instant::now();
                while !shared.audio_done.load(Ordering::Relaxed) && waited.elapsed() < Duration::from_secs(30) { thread::sleep(Duration::from_millis(50)); }
            }
            let mut worked = false;
            for (track, live) in tracks.iter().zip(&mut states) {
                worked |= catch_up(&shared.app, &shared.folder, track, model, language, live, last, true, &mut |_| {})?;
            }
            if last { return Ok(()); }
            if !worked { thread::sleep(Duration::from_millis(500)); }
        }
    })();
    if let Err(error) = result { crate::debug_log!("recorder", "Live transcription stopped: {error}"); }
}

// Whether the recording's live transcriber is still working on it.
fn live_running(folder: &Path) -> bool { LIVE.lock().unwrap().iter().any(|(f, h)| f == folder && !h.is_finished()) }

// Waits for the recording's live transcriber, if one is still working on its tails.
fn wait_for_live(folder: &Path, mut progress: impl FnMut()) {
    while live_running(folder) {
        progress();
        thread::sleep(Duration::from_millis(300));
    }
}

fn write_frames(jobs: mpsc::Receiver<Job>, thumb: PathBuf) {
    for (file, width, height, rgb, small) in jobs {
        let mut result = encode_png(width, height, png::ColorType::Rgb, &rgb).and_then(|png| fs::write(&file, png).map_err(text));
        if let Some((w, h, rgb)) = small {
            result = result.and(encode_png(w, h, png::ColorType::Rgb, &rgb).and_then(|png| fs::write(&thumb, png).map_err(text)));
        }
        if let Err(error) = result { crate::debug_log!("recorder", "Key frame failed: {error}"); }
    }
}

// No capture border: the recorder UI draws its own frame window.
// The minimum interval is 3/4 of a frame: a whole frame drops refreshes that land a little early.
fn capture<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(item: T, fps: u32, cursor: bool, recorder: Recorder) -> Result<CaptureControl<Recorder, String>> {
    let cursor = if cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    Recorder::start_free_threaded(Settings::new(item, cursor, DrawBorderSettings::WithoutBorder, SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(Duration::from_micros(750_000 / u64::from(fps))), DirtyRegionSettings::Default, ColorFormat::Bgra8, recorder))
        .map_err(text)
}

pub(crate) fn window_size(hwnd: isize) -> Result<(u32, u32)> {
    let item: GraphicsCaptureItemType = Window::from_raw_hwnd(hwnd as _).try_into().map_err(|_| t("error.recorder-no-source"))?;
    let GraphicsCaptureItemType::Window((item, _)) = item else { return Err(t("error.recorder-no-source")) };
    let size = item.Size().map_err(text)?;
    Ok((size.Width.max(0) as u32, size.Height.max(0) as u32))
}

fn launch(app: AppHandle, options: &Options, monitors: &[Monitor], folder: &Path, size: (u32, u32), crop: (u32, u32), live: Option<(String, String)>, gate: bool) -> Result<(Arc<Shared>, Parts)> {
    let (levels, tw, th) = target_size(size.0, size.1, options.height);
    fs::create_dir(folder.join("frames")).map_err(text)?;
    let encoder = Encoders::new(folder, (tw, th), options)?;
    let wavs = [
        options.mic.then(|| Wav::create(folder, AUDIO_TRACKS[0])).transpose()?,
        options.system.then(|| Wav::create(folder, AUDIO_TRACKS[1])).transpose()?,
    ];
    let (send, receive) = mpsc::channel();
    let thumb = folder.join("thumb.png");
    let writer = thread::spawn(move || write_frames(receive, thumb));
    let (window, origin) = match options.source {
        Source::Window(hwnd) => (Some(hwnd), window_origin(hwnd).unwrap_or_default()),
        Source::Monitor(index) | Source::Region(index, _) => { let (x, y) = monitor_origin(&monitors[index]); (None, (x + crop.0 as i32, y + crop.1 as i32)) }
    };
    let shared = Arc::new(Shared {
        app, folder: folder.to_path_buf(), origin: Instant::now(), video_start: OnceLock::new(), stop: AtomicBool::new(false), ended: AtomicBool::new(false), audio_done: AtomicBool::new(false),
        click: AtomicU64::new(0), encoder: Mutex::new(Some(encoder)), frames: Mutex::new(Vec::new()), writer: Mutex::new(Some(send)),
        pointer: Mutex::new(Pointer { origin, ..Pointer::default() }), levels, game: options.game, pause: Mutex::default(), meter: Arc::default(),
    });
    let mut threads = Vec::new();
    if options.mic || options.system {
        let mut sources = Vec::new();
        for (on, is_mic, gain) in [(options.mic, true, options.mic_gain), (options.system, false, options.system_gain)] {
            if !on { continue; }
            let queue = Queue::default();
            sources.push((is_mic, gain, queue.clone()));
            let (shared, device, app) = (shared.clone(), options.mic_device.clone().filter(|_| is_mic), options.app.filter(|_| !is_mic));
            threads.push(thread::spawn(move || record_audio(&shared.stop, &queue, device, !is_mic, app)));
        }
        let (shared, noise, gate) = (shared.clone(), options.mic && options.noise, options.mic && gate);
        threads.push(thread::spawn(move || mix(&shared, sources, wavs, noise, gate)));
    }
    let zoom = options.zoom.then(|| Zoom { z: 1.0, center: (tw as f32 / 2.0, th as f32 / 2.0), last: None, copy: Vec::new() });
    let recorder = Recorder { shared: shared.clone(), crop, size, levels, target: (tw, th), gpu: None, buffer: Vec::new(), clean: Vec::new(), has_overlay: false, keys: Keys::default(),
        clicks: options.clicks, game: options.game, window, origin, zoom, frame_ticks: 10_000_000 / i64::from(options.fps), first_timestamp: None, last_timestamp: None };
    let control = match options.source {
        Source::Window(hwnd) => capture(Window::from_raw_hwnd(hwnd as _), options.fps, options.cursor, recorder),
        Source::Monitor(index) | Source::Region(index, _) => capture(monitors[index], options.fps, options.cursor, recorder),
    };
    match control {
        Ok(control) => {
            if !options.game {
                let callback = control.callback();
                let recording = shared.clone();
                let every = Duration::from_micros(1_000_000 / u64::from(options.fps));
                threads.push(thread::spawn(move || watch_clicks(&recording, every, |now| {
                    let Some(mut recorder) = callback.try_lock() else { return };
                    if !(recorder.clicks || recorder.zoom.is_some()) || !recorder.animating(now) { return; }
                    // Ticking every frame, the held sample lands a frame back: a 2-frame gap each tick.
                    let gap = recorder.frame_ticks;
                    if let Err(error) = recorder.hold_video(active_ms(&recording), gap) {
                        crate::debug_log!("recorder", "Recording failed: {error}");
                        ended(&recording);
                    }
                })));
            }
            let recorder = control.callback();
            let recording = shared.clone();
            threads.push(thread::spawn(move || emit_levels(&recording.app, &recording.meter, || {
                let Some(mut recorder) = recorder.try_lock() else { return };
                if recording.pause.lock().unwrap().paused() { return; }
                // WGC only sends changes. Reuse the last frame every few ticks when idle.
                if let Err(error) = recorder.hold_video(active_ms(&recording), 500 * 10_000) {
                    crate::debug_log!("recorder", "Recording failed: {error}");
                    ended(&recording);
                }
            })));
            let tracks: Vec<&'static str> = [options.mic, options.system].into_iter().zip(AUDIO_TRACKS).filter_map(|(on, name)| on.then_some(name)).collect();
            if let Some((model, language)) = live.filter(|_| !tracks.is_empty()) {
                let transcriber = shared.clone();
                let handle = thread::spawn(move || live_transcribe(&transcriber, &model, &language, &tracks));
                let mut running = LIVE.lock().unwrap();
                running.retain(|(_, h)| !h.is_finished());
                running.push((folder.to_path_buf(), handle));
            }
            Ok((shared, Parts { control, threads, writer }))
        }
        Err(error) => {
            shared.stop.store(true, Ordering::Relaxed);
            shared.meter.stop.store(true, Ordering::Relaxed);
            threads.into_iter().for_each(|t| { let _ = t.join(); });
            drop(shared.encoder.lock().unwrap().take());
            drop(shared.writer.lock().unwrap().take());
            let _ = writer.join();
            Err(error)
        }
    }
}

fn start(app: AppHandle, options: &Value) -> Result<Value> {
    let _ = wasapi::initialize_mta();
    let mut session = SESSION.lock().unwrap();
    if session.is_some() { return Err(t("error.recorder-busy")); }
    // Present when the renderer wants the audio transcribed while it records.
    let live = options["model"].as_str().zip(options["language"].as_str()).map(|(m, l)| (m.to_owned(), l.to_owned()));
    let monitors = Monitor::enumerate().map_err(text)?;
    let sizes = monitors.iter().map(|m| Ok((m.width().map_err(text)?, m.height().map_err(text)?))).collect::<Result<Vec<_>>>()?;
    let gate = flag(options, "gate")?;
    let options = parse_options(options, &sizes, window_exists)?;
    stop_monitor();
    if let Some(id) = &options.mic_device { wasapi::DeviceEnumerator::new().and_then(|e| e.get_device(id)).map_err(text)?; }
    // The client is not Send: tried here to fail early, opened again on the audio thread.
    if let Some(pid) = options.app { app_loopback(pid).map_err(text)?; }
    let (kind, crop, size) = match options.source {
        Source::Monitor(index) => ("monitor", (0, 0), sizes[index]),
        Source::Region(_, [x, y, w, h]) => ("region", (x, y), (w, h)),
        Source::Window(hwnd) => ("window", (0, 0), window_size(hwnd)?),
    };
    let size = (size.0 & !1, size.1 & !1);
    if size.0 < 16 || size.1 < 16 { return Err(t("error.recorder-no-source")); }
    let root = root()?;
    fs::create_dir_all(&root).map_err(text)?;
    let id = local_id();
    let folder = root.join(&id);
    match fs::create_dir(&folder) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(t("error.recorder-busy")),
        result => result.map_err(text)?,
    }
    let started = now_ms();
    let (shared, parts) = launch(app.clone(), &options, &monitors, &folder, size, crop, live, gate).inspect_err(|_| { let _ = fs::remove_dir_all(&folder); })?;
    *session = Some(Session { id, started, kind, mic: options.mic, system: options.system, shared, parts: Some(parts) });
    let _ = app.emit("recorder:state", [json!({"recording": true, "started": started})]);
    emit_state(&app, "recording", 0, &folder);
    Ok(json!({"ok": true}))
}

pub(crate) fn window_exists(hwnd: isize) -> bool { unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(hwnd as _))).as_bool() } }

// None when there is nothing to stop; `only` limits it to that session.
fn stop(only: Option<&Arc<Shared>>) -> Option<Result<Value>> {
    let (parts, shared, started, kind, mic, system) = {
        let mut session = SESSION.lock().unwrap();
        let s = session.as_mut().filter(|s| s.parts.is_some() && only.is_none_or(|o| Arc::ptr_eq(o, &s.shared)))?;
        (s.parts.take().unwrap(), s.shared.clone(), s.started, s.kind, s.mic, s.system)
    };
    let result = (|| {
        let recorder = parts.control.callback();
        if let Err(error) = parts.control.stop() { crate::debug_log!("recorder", "Capture ended with: {error}"); }
        shared.stop.store(true, Ordering::Relaxed);
        shared.meter.stop.store(true, Ordering::Relaxed);
        let stop_ms = shared.origin.elapsed().as_millis() as u64;
        let start = shared.video_start.get().map(|s| s.duration_since(shared.origin).as_millis() as u64);
        let duration = {
            let mut pause = shared.pause.lock().unwrap();
            pause.set(false, stop_ms);
            start.map_or(0, |start| stop_ms.saturating_sub(start) - pause.excluded(start, stop_ms))
        };
        parts.threads.into_iter().for_each(|t| { let _ = t.join(); });
        // Epoch ms of the first frame, which video and key frame times count from.
        let video_start = shared.video_start.get().map_or(started, |s| now_ms().saturating_sub(s.elapsed().as_millis() as u64));
        let sent = {
            let mut recorder = recorder.lock();
            let min_gap = recorder.frame_ticks / 2;
            recorder.hold_video(duration, min_gap)
        };
        let encoder = shared.encoder.lock().unwrap().take();
        let encoded = encoder.map_or(Ok(()), |e| e.finish(&shared.folder));
        drop(shared.writer.lock().unwrap().take());
        let _ = parts.writer.join();
        let frames = shared.frames.lock().unwrap().clone();
        fs::write(shared.folder.join("frames.json"), serde_json::to_vec(&frames).map_err(text)?).map_err(text)?;
        let start = start.unwrap_or(0);
        let pauses = shared.pause.lock().unwrap().since(start);
        if !shared.game {
            let mut events = shared.pointer.lock().unwrap().events.clone();
            // Click times (since the origin) lose the paused time, like the video's.
            let shift = |ms: u64| start + unpause(ms.saturating_sub(start), &pauses);
            for e in &mut events { (e.ms, e.up_ms) = (shift(e.ms), shift(e.up_ms)); }
            let clicks = click_events(&events, start, shared.levels);
            fs::write(shared.folder.join("clicks.json"), serde_json::to_vec(&clicks).map_err(text)?).map_err(text)?;
        }
        fs::write(shared.folder.join("meta.json"), json!({"started": started, "videoStart": video_start, "duration": duration, "kind": kind, "hasMic": mic, "hasSystem": system, "pauses": pauses}).to_string()).map_err(text)?;
        sent.and(encoded)?;
        item(&shared.folder).ok_or_else(|| t("error.recorder-not-found"))
    })();
    *SESSION.lock().unwrap() = None;
    Some(result)
}

fn item(folder: &Path) -> Option<Value> {
    let video = folder.join("recording.mp4");
    let size = fs::metadata(&video).ok()?.len();
    let meta: Value = serde_json::from_slice(&fs::read(folder.join("meta.json")).ok()?).ok()?;
    let frames = fs::read(folder.join("frames.json")).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok()).map_or(0, |f| f.len());
    let thumbnail = fs::read(folder.join("thumb.png")).ok().map(|png| format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)));
    let id = folder.file_name()?.to_str()?;
    Some(json!({"id": id, "name": id, "title": recorded_of(id), "kind": meta["kind"], "video": video, "folder": folder, "started": meta["started"], "created": meta["started"],
        "duration": meta["duration"], "size": size, "thumbnail": thumbnail, "frames": frames, "notes": read_notes(folder).len(),
        "hasMic": meta["hasMic"].as_bool().unwrap_or(false), "hasSystem": meta["hasSystem"].as_bool().unwrap_or(false), "transcribing": live_running(folder)}))
}

// The id is the local start time, "YYYY-MM-DD HH-MM-SS".
fn recorded_of(id: &str) -> String { id.split_once(' ').map_or(id.to_owned(), |(day, time)| format!("{day} {}", time.replace('-', ":"))) }

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Note {
    id: u64,
    ms: u64,
    text: String,
}

const MAX_NOTE_CHARS: usize = 2000;

// Trimmed text, never empty; the id is one past the highest, and the notes stay in time order.
fn add_note(notes: &mut Vec<Note>, text: &str, ms: u64) -> Result<Note> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_NOTE_CHARS { return Err(t("error.invalid-request")); }
    let note = Note { id: notes.iter().map(|n| n.id).max().map_or(1, |id| id + 1), ms, text: text.to_owned() };
    notes.push(note.clone());
    notes.sort_by_key(|n| (n.ms, n.id));
    Ok(note)
}

fn remove_note(notes: &mut Vec<Note>, id: u64) -> Result<()> {
    let at = notes.iter().position(|n| n.id == id).ok_or_else(|| t("error.invalid-request"))?;
    notes.remove(at);
    Ok(())
}

fn read_notes(folder: &Path) -> Vec<Note> {
    fs::read(folder.join("notes.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

static NOTES: Mutex<()> = Mutex::new(());

// Edits the notes of a finished recording (`recording`) or the running one, saved to its notes.json.
// The closure gets the notes and the time to note: the elapsed recording time, or 0 for a finished one.
fn edit_notes(recording: Option<&str>, edit: impl FnOnce(&mut Vec<Note>, u64) -> Result<Value>) -> Result<Value> {
    let _guard = NOTES.lock().unwrap();
    let (folder, ms) = match recording {
        Some(id) => (folder_of(&root()?, id)?, 0),
        None => {
            let shared = SESSION.lock().unwrap().as_ref().filter(|s| s.parts.is_some()).map(|s| s.shared.clone()).ok_or_else(|| t("error.recorder-not-recording"))?;
            (shared.folder.clone(), active_ms(&shared))
        }
    };
    let mut notes = read_notes(&folder);
    let result = edit(&mut notes, ms)?;
    let part = folder.join("notes.json.part");
    fs::write(&part, serde_json::to_vec(&notes).map_err(text)?).map_err(text)?;
    fs::rename(&part, folder.join("notes.json")).map_err(text)?;
    Ok(result)
}

fn for_chat(app: &AppHandle, id: &str, model: Option<String>, language: Option<String>) -> Result<Value> {
    let folder = folder_of(&root()?, id)?;
    let meta: Value = fs::read(folder.join("meta.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| t("error.recorder-not-found"))?;
    let frames: Vec<KeyFrame> = serde_json::from_slice(&fs::read(folder.join("frames.json")).map_err(|_| t("error.recorder-not-found"))?).map_err(text)?;
    let chosen: Vec<&KeyFrame> = select_frames(&frames).into_iter().map(|i| &frames[i]).collect();
    let voice = match fs::read(folder.join("voice.json")) {
        Ok(bytes) => Some(without_echo(serde_json::from_slice(&bytes).map_err(text)?)),
        Err(_) => None,
    };
    // Tracks to transcribe locally; a live transcriber may have most of it done already.
    let tracks: Vec<&str> = if model.is_some() && language.is_some() {
        AUDIO_TRACKS.into_iter().filter(|n| folder.join(n).exists() && !(*n == "mic.wav" && voice.is_some())).collect()
    } else { Vec::new() };
    let total = tracks.iter().map(|n| track_ms(&folder.join(n))).sum::<u64>() / tracks.len().max(1) as u64;
    let upto = std::cell::RefCell::new(tracks.iter().map(|n| (*n, 0u64)).collect::<Vec<_>>());
    let report = |track: &str, ms: u64| {
        let mut upto = upto.borrow_mut();
        if let Some(entry) = upto.iter_mut().find(|(n, _)| *n == track) { entry.1 = ms; }
        let _ = app.emit("recorder:transcribe", [upto.iter().map(|(_, ms)| ms).sum::<u64>() / upto.len().max(1) as u64, total]);
    };
    if !tracks.is_empty() {
        report(tracks[0], 0);
        wait_for_live(&folder, || tracks.iter().for_each(|n| report(n, read_live(&folder, n).upto_ms)));
    }
    let whisper = |name: &str| -> Result<Option<Vec<Segment>>> {
        let (Some(model), Some(language)) = (&model, &language) else { return Ok(None) };
        if !tracks.contains(&name) { return Ok(None); }
        let mut live = read_live(&folder, name);
        report(name, live.upto_ms);
        catch_up(app, &folder, name, model, language, &mut live, true, false, &mut |ms| report(name, ms))?;
        Ok(Some(live.segments))
    };
    let speech = match voice {
        Some(speech) => Some(speech),
        None => whisper("mic.wav")?,
    };
    let audio = whisper("system.wav")?;
    let notes = read_notes(&folder);
    let transcribed = speech.is_some() || audio.is_some();
    let (speech, audio) = (speech.unwrap_or_default(), audio.unwrap_or_default());
    let recorded = recorded_of(id);
    let transcript = folder.join("transcript.md");
    let lines: Vec<String> = said_lines(&speech, &audio).into_iter().map(|(_, line)| line).collect();
    let said = if lines.is_empty() { "No speech transcript.".to_owned() } else { lines.join("\n") };
    fs::write(&transcript, format!("# Transcript\n\nScreen recording of {recorded}.\n\n{said}\n")).map_err(text)?;
    // The raw audio too, so a model that says it has no audio can be pointed at it.
    let tracks: Vec<PathBuf> = AUDIO_TRACKS.iter().map(|n| folder.join(n)).filter(|p| p.exists()).collect();
    let heard: String = tracks.iter().map(|p| format!("Audio track: {}\n", p.display())).collect();
    let links = format!("Full transcript: {}\n{heard}All {} key frames: {}\n\n", transcript.display(), frames.len(), folder.join("frames").display());
    let file = folder.join("timeline.md");
    fs::write(&file, timeline_with_notes(&recorded, meta["duration"].as_u64().unwrap_or(0), &chosen, &speech, &audio, &notes, &links)).map_err(text)?;
    let mut files = vec![file];
    files.extend(chosen.iter().map(|f| folder.join("frames").join(file_name(&f.file))));
    Ok(json!({"files": files, "transcript": transcribed, "recorded": recorded, "audio": tracks, "length": clock(meta["duration"].as_u64().unwrap_or(0))}))
}

pub(crate) async fn blocking(work: impl FnOnce() -> Result<Value> + Send + 'static) -> Value {
    match tauri::async_runtime::spawn_blocking(work).await.map_err(text).and_then(|r| r) { Ok(value) => value, Err(error) => json!({"error": error}) }
}

#[tauri::command]
pub async fn recorder_sources(app: AppHandle) -> Value {
    blocking(move || {
        let _ = wasapi::initialize_mta();
        // Windows' scale factor and work area come from Tauri, matched to the captured monitor by its origin.
        let screens = app.available_monitors().map_err(text)?;
        let monitors: Vec<Value> = Monitor::enumerate().map_err(text)?.iter().enumerate()
            .map(|(index, m)| {
                let ((x, y), width, height) = (monitor_origin(m), m.width().unwrap_or(0), m.height().unwrap_or(0));
                let screen = screens.iter().find(|s| (s.position().x, s.position().y) == (x, y));
                let work = screen.map_or_else(|| json!({"x": x, "y": y, "w": width, "h": height}), |s| {
                    let area = s.work_area();
                    json!({"x": area.position.x, "y": area.position.y, "w": area.size.width, "h": area.size.height})
                });
                json!({"index": index, "name": m.name().unwrap_or_default(), "x": x, "y": y, "width": width, "height": height, "sf": screen.map_or(1.0, |s| s.scale_factor()), "work": work})
            }).collect();
        let own = std::process::id();
        let windows: Vec<Value> = Window::enumerate().map_err(text)?.into_iter().filter_map(|w| {
            let title = w.title().ok().filter(|t| !t.trim().is_empty())?;
            let pid = w.process_id().ok().filter(|&pid| pid != own)?;
            Some(json!({"hwnd": w.as_raw_hwnd() as isize, "title": title, "process": w.process_name().unwrap_or_default(), "pid": pid}))
        }).collect();
        let devices = wasapi::DeviceEnumerator::new().and_then(|e| e.get_device_collection(wasapi::Direction::Capture)).map_err(text)?;
        let mics: Vec<Value> = (&devices).into_iter().filter_map(|d| {
            let d = d.ok()?;
            Some(json!({"id": d.get_id().ok()?, "name": d.get_friendlyname().unwrap_or_default()}))
        }).collect();
        Ok(json!({"monitors": monitors, "windows": windows, "mics": mics}))
    }).await
}

// One frame of a monitor or window as RGBA, without the yellow capture border; Deck Snap takes its images this way too.
pub(crate) fn grab<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(item: T, cursor: bool) -> Result<(u32, u32, Vec<u8>)> {
    let (send, receive) = mpsc::channel();
    let cursor = if cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    let control = Snapshot::start_free_threaded(Settings::new(item, cursor, DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default, MinimumUpdateIntervalSettings::Default, DirtyRegionSettings::Default, ColorFormat::Bgra8, send)).map_err(text)?;
    let frame = receive.recv_timeout(Duration::from_secs(5)).map_err(text);
    let _ = control.stop();
    let (width, height, mut pixels) = frame??;
    for p in pixels.chunks_exact_mut(4) { p.swap(0, 2); p[3] = 255; }
    Ok((width, height, pixels))
}

fn snapshot<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(item: T) -> Result<Value> {
    let (width, height, pixels) = grab(item, false)?;
    let png = encode_png(width, height, png::ColorType::Rgba, &pixels)?;
    Ok(json!({"png": base64::engine::general_purpose::STANDARD.encode(png), "width": width, "height": height}))
}

// One monitor, or with `hwnd` that window.
#[tauri::command]
pub async fn recorder_snapshot(monitor: usize, hwnd: Option<isize>) -> Value {
    blocking(move || {
        if let Some(hwnd) = hwnd {
            if hwnd == 0 || !window_exists(hwnd) { return Err(t("error.recorder-no-source")); }
            return snapshot(Window::from_raw_hwnd(hwnd as _));
        }
        snapshot(Monitor::enumerate().map_err(text)?.into_iter().nth(monitor).ok_or_else(|| t("error.recorder-no-source"))?)
    }).await
}

// The screen rectangle (physical pixels) of a monitor, window or region.
pub(crate) fn rect_of(source: &Source, monitor: impl Fn(usize) -> ((i32, i32), (u32, u32)), window: impl Fn(isize) -> Result<((i32, i32), (u32, u32))>) -> Result<Value> {
    let ((x, y), (w, h)) = match *source {
        Source::Monitor(index) => monitor(index),
        Source::Window(hwnd) => window(hwnd)?,
        Source::Region(index, [x, y, w, h]) => { let ((ox, oy), _) = monitor(index); ((ox + x as i32, oy + y as i32), (w, h)) }
    };
    Ok(json!({"x": x, "y": y, "w": w, "h": h}))
}

#[tauri::command]
pub async fn recorder_target_rect(options: Value) -> Value {
    blocking(move || {
        let monitors = Monitor::enumerate().map_err(text)?;
        let sizes = monitors.iter().map(|m| Ok((m.width().map_err(text)?, m.height().map_err(text)?))).collect::<Result<Vec<_>>>()?;
        let source = parse_source(&options, &sizes, window_exists)?;
        rect_of(&source, |i| (monitor_origin(&monitors[i]), sizes[i]), |hwnd| {
            Ok((window_origin(hwnd).ok_or_else(|| t("error.recorder-no-source"))?, window_size(hwnd)?))
        })
    }).await
}

#[tauri::command]
pub async fn recorder_start(app: AppHandle, options: Value) -> Value { blocking(move || start(app, &options)).await }

#[tauri::command]
pub async fn recorder_stop(app: AppHandle) -> Value {
    blocking(move || {
        let folder = SESSION.lock().unwrap().as_ref().map(|s| s.shared.folder.clone());
        let result = stop(None).ok_or_else(|| t("error.recorder-not-recording"))?;
        let _ = app.emit("recorder:state", [json!({"recording": false, "started": null})]);
        if let (Some(folder), Ok(item)) = (folder, &result) { emit_state(&app, "stopped", item["duration"].as_u64().unwrap_or(0), &folder); }
        Ok(json!({"recording": result?}))
    }).await
}

// {recording, started, paused, ms, id, muted: {mic, system}}; ms is the recording time without pauses.
#[tauri::command]
pub async fn recorder_state() -> Value {
    match SESSION.lock().unwrap().as_ref().filter(|s| s.parts.is_some()) {
        Some(s) => {
            let muted = |i: usize| s.shared.meter.muted[i].load(Ordering::Relaxed);
            json!({"recording": true, "started": s.started, "paused": s.shared.pause.lock().unwrap().paused(), "ms": active_ms(&s.shared), "id": s.id,
                "muted": {"mic": muted(0), "system": muted(1)}})
        }
        None => json!({"recording": false, "started": null, "paused": false, "ms": 0, "id": null, "muted": {"mic": false, "system": false}}),
    }
}

#[tauri::command]
pub async fn recorder_pause(app: AppHandle, paused: bool) -> Value {
    blocking(move || {
        let shared = SESSION.lock().unwrap().as_ref().filter(|s| s.parts.is_some()).map(|s| s.shared.clone()).ok_or_else(|| t("error.recorder-not-recording"))?;
        let changed = shared.pause.lock().unwrap().set(paused, shared.origin.elapsed().as_millis() as u64);
        let ms = active_ms(&shared);
        if changed { emit_state(&app, if paused { "paused" } else { "recording" }, ms, &shared.folder); }
        Ok(json!({"ok": true, "paused": paused, "ms": ms}))
    }).await
}

#[tauri::command]
pub async fn recorder_mute(source: String, muted: bool) -> Value {
    blocking(move || {
        let index = match source.as_str() { "mic" => 0, "system" => 1, _ => return Err(t("error.invalid-request")) };
        let session = SESSION.lock().unwrap();
        let s = session.as_ref().filter(|s| s.parts.is_some()).ok_or_else(|| t("error.recorder-not-recording"))?;
        s.shared.meter.muted[index].store(muted, Ordering::Relaxed);
        Ok(json!({"ok": true, "source": source, "muted": muted}))
    }).await
}

// Notes of the running recording, or of the finished one named by `recording`; `ms` places a note in a finished one (default 0).
#[tauri::command]
pub async fn recorder_note_add(text: String, recording: Option<String>, ms: Option<u64>) -> Value {
    blocking(move || edit_notes(recording.as_deref(), |notes, running| {
        let note = add_note(notes, &text, if recording.is_some() { ms.unwrap_or(0) } else { running })?;
        Ok(json!({"id": note.id, "ms": note.ms}))
    })).await
}

#[tauri::command]
pub async fn recorder_note_delete(id: u64, recording: Option<String>) -> Value {
    blocking(move || edit_notes(recording.as_deref(), |notes, _| remove_note(notes, id).map(|_| json!({"ok": true})))).await
}

// Some starts metering the microphone and the computer's sound without writing files; None stops it.
#[tauri::command]
pub async fn recorder_monitor(app: AppHandle, options: Option<Value>) -> Value { blocking(move || monitor(app, options)).await }

#[tauri::command]
pub async fn recorder_folder() -> Value { blocking(|| Ok(json!({"folder": root()?}))).await }

#[tauri::command]
pub async fn recorder_space(options: Value) -> Value {
    blocking(move || {
        let (fps, limit, game) = quality(&options)?;
        let (width, height) = (options["width"].as_u64(), options["sourceHeight"].as_u64());
        let size = width.zip(height).and_then(|(w, h)| Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?)))
            .filter(|&(w, h)| w >= 16 && h >= 16);
        let bytes = free_bytes(&root()?)?;
        let sources = u32::from(flag(&options, "mic")?) + u32::from(flag(&options, "system")?);
        let separate = flag(&options, "tracks")?;
        let seconds = size.map(|(w, h)| {
            let (_, w, h) = target_size(w, h, limit);
            recording_seconds(bytes, video_bitrate(w, h, fps, game), sources, separate)
        });
        Ok(json!({"bytes": bytes, "seconds": seconds}))
    }).await
}

#[tauri::command]
pub async fn recorder_set_folder(folder: String) -> Value {
    blocking(move || {
        let file = config_file().ok_or_else(|| t("error.no-user-folder"))?;
        Ok(json!({"folder": save_folder(&file, &folder)?}))
    }).await
}

#[tauri::command]
pub async fn recorder_list() -> Value {
    blocking(|| {
        let mut items: Vec<Value> = fs::read_dir(root()?).map(|dir| dir.filter_map(|e| item(&e.ok()?.path())).collect()).unwrap_or_default();
        items.sort_by_key(|i| std::cmp::Reverse(i["started"].as_u64().unwrap_or(0)));
        let total: u64 = items.iter().filter_map(|i| i["size"].as_u64()).sum();
        Ok(json!({"recordings": items, "totalBytes": total}))
    }).await
}

#[tauri::command]
pub async fn recorder_delete(id: String) -> Value {
    blocking(move || {
        let folder = folder_of(&root()?, &id)?;
        if SESSION.lock().unwrap().as_ref().is_some_and(|s| s.id == id) { return Err(t("error.recorder-busy")); }
        fs::remove_dir_all(folder).map_err(text)?;
        Ok(json!({"ok": true}))
    }).await
}

#[tauri::command]
pub async fn recorder_reveal(app: AppHandle, id: String) -> Value {
    blocking(move || {
        app.opener().reveal_item_in_dir(folder_of(&root()?, &id)?.join("recording.mp4")).map_err(text)?;
        Ok(json!({"ok": true}))
    }).await
}

#[tauri::command]
pub async fn recorder_play(app: AppHandle, id: String) -> Value {
    blocking(move || {
        let video = folder_of(&root()?, &id)?.join("recording.mp4");
        app.opener().open_path(video.to_string_lossy(), None::<&str>).map_err(text)?;
        Ok(json!({"ok": true}))
    }).await
}

#[tauri::command]
pub async fn recorder_open_folder(app: AppHandle) -> Value {
    blocking(move || {
        let folder = root()?;
        // Nothing recorded yet: there is no folder to open.
        fs::create_dir_all(&folder).map_err(text)?;
        app.opener().open_path(folder.to_string_lossy(), None::<&str>).map_err(text)?;
        Ok(json!({"ok": true}))
    }).await
}

#[tauri::command]
pub async fn recorder_for_chat(app: AppHandle, id: String, model: Option<String>, language: Option<String>) -> Value {
    blocking(move || for_chat(&app, &id, model, language)).await
}

#[tauri::command]
pub async fn recorder_voice(id: String, segments: Value) -> Value {
    blocking(move || {
        let folder = folder_of(&root()?, &id)?;
        let meta: Value = fs::read(folder.join("meta.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| t("error.recorder-not-found"))?;
        let video_start = meta["videoStart"].as_u64().or_else(|| meta["started"].as_u64()).unwrap_or(0);
        // The segments' times count the paused time, the video's do not.
        let pauses: Vec<(u64, u64)> = meta["pauses"].as_array().map(|l| l.iter().filter_map(|p| Some((p[0].as_u64()?, p[1].as_u64()?))).collect()).unwrap_or_default();
        let voice: Vec<Segment> = voice_segments(&segments, video_start)?.into_iter().map(|(a, b, said)| (unpause(a, &pauses), unpause(b, &pauses), said)).collect();
        fs::write(folder.join("voice.json"), serde_json::to_vec(&voice).map_err(text)?).map_err(text)?;
        Ok(json!({"ok": true}))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ms: u64, reason: &str) -> KeyFrame { KeyFrame { ms, reason: reason.into(), file: format!("frames/{ms:08}.png") } }

    #[test]
    fn audio_processing_flags_are_independent_and_off_by_default() {
        let base = json!({"kind": "monitor", "monitor": 0, "mic": true, "system": true, "fps": 30, "height": 1080});
        let parse = |options: &Value| -> Result<_> {
            let parsed = parse_options(options, &[(1920, 1080)], |_| false)?;
            Ok((parsed.noise, flag(options, "gate")?, parsed.tracks))
        };
        assert_eq!(parse(&base).unwrap(), (false, false, false));
        for (key, expected) in [
            ("noise", (true, false, false)), ("gate", (false, true, false)), ("tracks", (false, false, true)),
        ] {
            let mut options = base.clone();
            options[key] = json!(true);
            assert_eq!(parse(&options).unwrap(), expected);
            options[key] = json!("true");
            assert!(parse(&options).is_err(), "{key}");
        }
    }

    #[test]
    fn disk_time_uses_encoder_quality_and_audio_storage() {
        let (fps, limit, game) = quality(&json!({"fps": 30, "height": 1080, "game": true})).unwrap();
        let (_, width, height) = target_size(3840, 2160, limit);
        assert_eq!((width, height, fps), (1920, 1080, 60));
        assert_eq!(video_bitrate(width, height, 30, false), 7_776_000);
        assert_eq!(video_bitrate(width, height, fps, game), 31_104_000);
        assert_eq!(video_bitrate(16, 16, 30, false), 1_000_000);
        assert_eq!(recording_seconds(42_000_000_000, 31_104_000, 0, false), 10_802);
        assert_eq!(recording_seconds(42_000_000_000, 31_104_000, 2, false), 10_563);
        assert_eq!(recording_seconds(42_000_000_000, 31_104_000, 2, true), 10_314);
        assert_eq!(recording_seconds(0, 31_104_000, 1, true), 0);
    }

    #[test]
    fn denoise_uses_stereo_48khz_frames_and_flushes_aligned_audio() {
        let mut denoise = Denoise::new();
        let tone: [f32; DENOISE_FRAME] = std::array::from_fn(|i| (i as f32 * 0.04).sin() * 0.6);
        let mut mic: [f32; DENOISE_FRAME * 2] = std::array::from_fn(|i| if i % 2 == 0 { tone[i / 2] } else { 0.0 });
        let mut system = [0.25; DENOISE_FRAME * 2];
        assert_eq!(denoise.process(&mut [], &mut [], false), 0);
        assert_eq!(denoise.process(&mut mic, &mut system, false), DENOISE_FRAME * 2);
        assert_eq!(system, [0.0; DENOISE_FRAME * 2]);
        let mut reference = DenoiseState::new();
        let mut expected = [0.0; DENOISE_FRAME];
        reference.process_frame(&mut expected, &tone.map(|x| x * 32768.0));
        reference.process_frame(&mut expected, &[0.0; DENOISE_FRAME]);
        let (mut mic, mut system) = ([0.0; DENOISE_FRAME * 2], [0.0; DENOISE_FRAME * 2]);
        assert_eq!(denoise.process(&mut mic, &mut system, true), 0);
        assert_eq!(system, [0.25; DENOISE_FRAME * 2]);
        for (pair, sample) in mic.chunks_exact(2).zip(expected) {
            assert_eq!(pair, &[sample / 32768.0, 0.0]);
        }
        let mut mic = [0.0; DENOISE_FRAME * 2];
        denoise.process(&mut mic, &mut system, false);
        assert_eq!(mic, [0.0; DENOISE_FRAME * 2]);
    }

    #[test]
    fn saved_audio_tracks_keep_transcript_labels_and_timestamps() {
        let dir = std::env::temp_dir().join(format!("deck-rec-transcript-{}-{}", std::process::id(), now_ms()));
        fs::create_dir(&dir).unwrap();
        for (name, segments) in AUDIO_TRACKS.into_iter().zip([
            vec![(2_000, 4_000, "Microphone".into())], vec![(1_000, 3_000, "System".into())],
        ]) {
            let live = Live { upto_ms: 5_000, segments };
            save_live(&dir, name, &live).unwrap();
            assert_eq!(read_live(&dir, name).upto_ms, 5_000);
        }
        let [mic, system] = AUDIO_TRACKS.map(|name| read_live(&dir, name));
        assert_eq!(said_lines(&mic.segments, &system.segments), [
            (1_000, "[0:01-0:03] Audio says: System".into()),
            (2_000, "[0:02-0:04] User says: Microphone".into()),
        ]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mux_keeps_the_mixed_track_first_and_relocates_each_audio_track() {
        fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> { atom_bytes(kind, body).unwrap() }
        fn fixture(handlers: &[[u8; 4]], payload: u8) -> Vec<u8> {
            let mut mvhd = [0; 100];
            mvhd[12..16].copy_from_slice(&10_000_000u32.to_be_bytes());
            mvhd[96..].copy_from_slice(&(handlers.len() as u32 + 1).to_be_bytes());
            let mut moov = atom(b"mvhd", &mvhd);
            for (i, handler) in handlers.iter().enumerate() {
                let mut tkhd = [0; 84];
                tkhd[3] = 3;
                tkhd[12..16].copy_from_slice(&(i as u32 + 1).to_be_bytes());
                let mut trak = atom(b"tkhd", &tkhd);
                let mut hdlr = [0; 48];
                hdlr[8..12].copy_from_slice(handler);
                let mut mdia = atom(b"hdlr", &hdlr);
                let stco = atom(b"stco", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 8]);
                mdia.extend(atom(b"minf", &atom(b"stbl", &stco)));
                trak.extend(atom(b"mdia", &mdia));
                moov.extend(atom(b"trak", &trak));
            }
            [atom(b"mdat", &[payload]), atom(b"moov", &moov)].concat()
        }
        let dir = std::env::temp_dir().join(format!("deck-rec-mux-{}-{}", std::process::id(), now_ms()));
        fs::create_dir(&dir).unwrap();
        let base = dir.join("recording.mp4");
        let mic = dir.join("mic.mp4");
        let system = dir.join("system.mp4");
        let original = fixture(&[*b"vide", *b"soun"], 0x42);
        fs::write(&base, &original).unwrap();
        fs::write(&mic, fixture(&[*b"soun"], 0x43)).unwrap();
        let parts = [(mic, "Microphone"), (system.clone(), "System audio")];
        assert!(mux_tracks(&base, &parts).is_err());
        assert_eq!(fs::read(&base).unwrap(), original);
        fs::write(&system, fixture(&[*b"soun"], 0x44)).unwrap();
        mux_tracks(&base, &parts).unwrap();

        let data = fs::read(&base).unwrap();
        let (_, moov) = movie(&mut File::open(&base).unwrap()).unwrap();
        let mut cursor = Cursor::new(&moov);
        for i in 0..4 {
            let trak = Atom::find(&mut cursor, b"trak", moov.len() as u64).unwrap();
            let track = body(&moov, trak);
            let tkhd = body(track, child(track, b"tkhd").unwrap());
            assert_eq!(u32::from_be_bytes(mp4_number(tkhd, 12).unwrap()), i + 1);
            assert_eq!(tkhd[3] & 1 != 0, i < 2);
            if i >= 2 {
                let mdia = body(track, child(track, b"mdia").unwrap());
                let hdlr = body(mdia, child(mdia, b"hdlr").unwrap());
                assert!(hdlr[24..].starts_with(parts[(i - 2) as usize].1.as_bytes()));
                let minf = body(mdia, child(mdia, b"minf").unwrap());
                let stbl = body(minf, child(minf, b"stbl").unwrap());
                let co64 = body(stbl, child(stbl, b"co64").unwrap());
                let chunk = u64::from_be_bytes(mp4_number(co64, 8).unwrap()) as usize;
                assert_eq!(data[chunk], 0x41 + i as u8);
            }
            cursor.set_position(trak.end);
        }
        assert!(Atom::find(&mut cursor, b"trak", moov.len() as u64).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ring_age_advances_at_the_output_frame_time() {
        assert_eq!(ring_age(99, 100), None);
        assert_eq!(ring_age(100, 100), Some(0.0));
        assert_eq!(ring_age(325, 100), Some(0.5));
        assert_eq!(ring_age(550, 100), None);
    }

    #[test]
    fn quiet_cut_picks_the_quietest_window_of_the_last_five_seconds() {
        let mut samples = vec![1000i16; 30 * 16000];
        // Silence at 10 s is out of reach; the quiet 100 ms starting at 460000 is the one.
        samples[10 * 16000..10 * 16000 + 1600].fill(0);
        samples[460_000..461_600].fill(10);
        assert_eq!(quiet_cut(&samples), 460_800);
        // Ties go to the earliest window.
        assert_eq!(quiet_cut(&vec![5i16; 30 * 16000]), 25 * 16000 + 800);
        assert_eq!(quiet_cut(&[1, 2, 3]), 3);
    }

    #[test]
    fn spans_wait_for_thirty_seconds() {
        let samples = vec![100i16; 40 * 16000];
        assert_eq!(next_span(&samples[..29 * 16000], false), None);
        assert_eq!(next_span(&samples[..29 * 16000], true), Some(29 * 16000));
        assert_eq!(next_span(&samples[..4000], true), None);
        // 35 s or less goes whole at the end; otherwise a 30 s span cut in its last 5 s.
        assert_eq!(next_span(&samples[..35 * 16000], true), Some(35 * 16000));
        let cut = next_span(&samples, true).unwrap();
        assert!((25 * 16000..=30 * 16000).contains(&cut));
        assert_eq!(next_span(&samples[..31 * 16000], false), Some(cut));
    }

    #[test]
    fn live_and_tail_segments_join_in_order_without_repeats() {
        let live = vec![(0, 4000, "one".to_owned()), (5000, 9000, "two".to_owned()), (31000, 33000, "three".to_owned())];
        // The tail was transcribed from 30 s: its times count from there, and its first line was already live.
        let tail = vec![(1000, 3000, "three".to_owned()), (4000, 6000, "four".to_owned()), (0, 500, "early".to_owned())];
        let joined = join_live(&live, tail, 30_000);
        let said: Vec<&str> = joined.iter().map(|s| s.2.as_str()).collect();
        assert_eq!(said, ["one", "two", "early", "three", "four"]);
        assert_eq!(joined[2], (30_000, 30_500, "early".to_owned()));
        assert_eq!(joined[4], (34_000, 36_000, "four".to_owned()));
        assert!(joined.windows(2).all(|w| w[0].0 <= w[1].0));
        assert_eq!(join_live(&joined, vec![], 40_000), joined);
    }

    #[test]
    fn target_sizes_pick_the_mip_level() {
        assert_eq!(target_size(3840, 2160, 1080), (1, 1920, 1080));
        assert_eq!(target_size(2560, 1440, 1080), (1, 1280, 720));
        assert_eq!(target_size(1920, 1080, 720), (1, 960, 540));
        assert_eq!(target_size(1366, 768, 1080), (0, 1366, 768));
        assert_eq!(target_size(1367, 769, 1080), (0, 1366, 768));
        assert_eq!(target_size(3001, 1999, 720), (2, 750, 498));
        assert_eq!(target_size(1920, 1080, 1080), (0, 1920, 1080));
    }

    #[test]
    fn frame_selection() {
        let few: Vec<KeyFrame> = (0..20).map(|i| frame(i * 1000, "interval")).collect();
        assert_eq!(select_frames(&few), (0..20).collect::<Vec<_>>());
        // 5 events among 40 intervals: every event, then 15 evenly spaced intervals.
        let mut mixed: Vec<KeyFrame> = (0..45).map(|i| frame(i * 1000, if i % 9 == 0 { "click" } else { "interval" })).collect();
        mixed[0].reason = "start".into();
        let chosen = select_frames(&mixed);
        assert_eq!(chosen.len(), 20);
        assert!(chosen.windows(2).all(|w| mixed[w[0]].ms < mixed[w[1]].ms));
        assert_eq!(chosen.iter().filter(|&&i| mixed[i].reason != "interval").count(), 5);
        // 30 events: 20 of them evenly, the first kept, no intervals.
        let busy: Vec<KeyFrame> = (0..40).map(|i| frame(i * 1000, if i < 30 { "change" } else { "interval" })).collect();
        let chosen = select_frames(&busy);
        assert_eq!(chosen.len(), 20);
        assert_eq!(chosen[0], 0);
        assert!(chosen.iter().all(|&i| i < 30));
    }

    #[test]
    fn timeline_render() {
        let (a, b) = (frame(0, "start"), frame(75_500, "click"));
        let text = timeline("2026-11-27 14:03:05", 125_000, &[&a, &b], &[(1240, 3900, "Open the menu".into())], &[], "");
        assert_eq!(text, "# Screen recording\n\nRecorded 2026-11-27 14:03:05, 2:05 long. The attached images are its key frames, in this order. \"User says\" lines are the user's microphone and \"Audio says\" lines are the computer's sound.\n\n[0:00] Image 1 (start): 00000000.png\n[0:01-0:03] User says: Open the menu\n[1:15] Image 2 (click): 00075500.png\n");
        let text = timeline("x", 0, &[&a], &[], &[], "Links\n\n");
        assert!(text.ends_with("sound.\n\nLinks\n\nNo speech transcript.\n[0:00] Image 1 (start): 00000000.png\n"));
        let text = timeline("x", 0, &[&a, &b], &[], &[(30_000, 32_000, "Welcome back".into())], "");
        assert!(text.ends_with("sound.\n\n[0:00] Image 1 (start): 00000000.png\n[0:30-0:32] Audio says: Welcome back\n[1:15] Image 2 (click): 00075500.png\n"));
    }

    #[test]
    fn leftover_prompt_text_is_cut_from_phrases() {
        let lead = "no da todo el marco al final. Creo que podemos hacer que los bordes sean restringidos dentro";
        let seg = |t: &str| (0u64, 1u64, t.to_owned());
        let out = without_echo(vec![seg("Hola"), seg(&format!("{lead} de la ventana")), seg(&format!("{lead} en el recording")), seg(&format!("{lead} en el recording")),
            seg(&format!("{lead} en el recording Si yo agarro esto")), seg("Hola otra vez")]);
        let said: Vec<&str> = out.iter().map(|s| s.2.as_str()).collect();
        assert_eq!(said, ["Hola", &format!("{lead} de la ventana"), "en el recording", "Si yo agarro esto", "Hola otra vez"]);
    }

    #[test]
    fn voice_segments_validation() {
        let segments = json!([{"start": 1_000_500, "end": 1_002_000, "text": " Open the menu "}, {"start": 999_000, "end": 1_000_100, "text": "Hi"}]);
        assert_eq!(voice_segments(&segments, 1_000_000).unwrap(), [(500, 2000, "Open the menu".into()), (0, 100, "Hi".to_owned())]);
        for bad in [json!([{"start": 5, "end": 4, "text": "x"}]), json!({"start": 1, "end": 2, "text": "x"}), json!([{"start": 1, "end": 2, "text": " "}])] {
            assert_eq!(voice_segments(&bad, 0).unwrap_err(), "Invalid request.", "{bad}");
        }
    }

    #[test]
    fn winrt_paths_are_absolute_with_backslashes() {
        let path = |p: &str| winrt_path(Path::new(p)).unwrap().to_string();
        assert_eq!(path("C:/Users/x/Clips/mic-audio.mp4"), r"C:\Users\x\Clips\mic-audio.mp4");
        assert_eq!(path(r"C:\Users/x\Clips/mic-audio.mp4"), r"C:\Users\x\Clips\mic-audio.mp4");
        assert!(Path::new(&path("Clips/mic-audio.mp4")).is_absolute());
    }

    #[test]
    fn wav_header_is_16k_mono_pcm() {
        let header = wav_header(32000);
        assert_eq!(header.len(), 44);
        assert_eq!(&header[..4], b"RIFF");
        assert_eq!(header[4..8], (32036u32).to_le_bytes());
        assert_eq!(&header[8..16], b"WAVEfmt ");
        assert_eq!(header[24..28], 16000u32.to_le_bytes());
        assert_eq!(header[34..36], 16u16.to_le_bytes());
        assert_eq!(&header[36..40], b"data");
        assert_eq!(header[40..44], 32000u32.to_le_bytes());
    }

    #[test]
    fn ids_must_be_folders_under_the_root() {
        let root = std::env::temp_dir().join(format!("frugal-recorder-test-{}", std::process::id()));
        fs::create_dir_all(root.join("2026-11-27 14-03-05")).unwrap();
        fs::write(root.join("file"), "").unwrap();
        assert_eq!(folder_of(&root, "2026-11-27 14-03-05").unwrap(), root.join("2026-11-27 14-03-05"));
        for id in ["", ".", "..", "../x", "2026-11-27 14-03-05/", "a\\b", "C:", "C:\\Windows", "/tmp", "missing", "file"] {
            assert_eq!(folder_of(&root, id).unwrap_err(), "The recording is no longer on disk.", "{id}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn options_validation() {
        let monitors = [(1920, 1080), (2560, 1440)];
        let ok = |options: Value| parse_options(&options, &monitors, |hwnd| hwnd == 42);
        let base = json!({"kind": "monitor", "monitor": 1, "mic": true, "micDevice": null, "system": false, "fps": 60, "height": 1080});
        assert_eq!(ok(base.clone()).unwrap(), Options { source: Source::Monitor(1), mic: true, mic_device: None, system: false, fps: 60, height: 1080,
            clicks: false, zoom: false, game: false, app: None, mic_gain: 1.0, system_gain: 1.0, cursor: true, noise: false, tracks: false });
        let with = |key: &str, value: Value| { let mut o = base.clone(); o[key] = value; ok(o) };
        assert!(!with("cursor", json!(false)).unwrap().cursor);
        assert!(with("cursor", json!(null)).unwrap().cursor);
        assert!(with("noise", json!(true)).unwrap().noise);
        assert!(with("tracks", json!(true)).unwrap().tracks);
        assert_eq!(with("micDevice", json!("{0.0.1}")).unwrap().mic_device.as_deref(), Some("{0.0.1}"));
        for height in [720, 1440, 2160] { assert_eq!(with("height", json!(height)).unwrap().height, height); }
        assert!(with("clicks", json!(true)).unwrap().clicks);
        assert!(with("zoom", json!(true)).unwrap().zoom);
        for (key, value) in [("fps", json!(24)), ("height", json!(480)), ("kind", json!("tab")), ("mic", json!("yes")), ("micDevice", json!(3)), ("monitor", json!(-1)),
            ("clicks", json!("yes")), ("zoom", json!(1)), ("cursor", json!("no")), ("noise", json!(1)), ("tracks", json!("yes")), ("game", json!("on")), ("app", json!(0)), ("app", json!(-4)), ("app", json!("12")), ("app", json!(1u64 << 33))] {
            assert_eq!(with(key, value).unwrap_err(), "Invalid request.", "{key}");
        }
        let mut game = base.clone();
        game["fps"] = json!(30);
        (game["game"], game["clicks"], game["zoom"]) = (json!(true), json!(true), json!(true));
        let game = ok(game).unwrap();
        assert_eq!((game.fps, game.clicks, game.zoom, game.game), (60, false, false, true));
        assert_eq!(with("app", json!(1234)).unwrap().app, None);
        let mut app = base.clone();
        (app["system"], app["app"]) = (json!(true), json!(1234));
        assert_eq!(ok(app).unwrap().app, Some(1234));
        assert_eq!(with("monitor", json!(2)).unwrap_err(), "The screen or window to record is no longer available.");
        let mut window = base.clone();
        window["kind"] = json!("window");
        window["hwnd"] = json!(42);
        assert_eq!(ok(window.clone()).unwrap().source, Source::Window(42));
        window["hwnd"] = json!(7);
        assert_eq!(ok(window).unwrap_err(), "The screen or window to record is no longer available.");
        let region = |x: u64, y: u64, w: u64, h: u64| { let mut o = base.clone(); o["kind"] = json!("region"); o["monitor"] = json!(0); o["rect"] = json!({"x": x, "y": y, "width": w, "height": h}); ok(o) };
        assert_eq!(region(100, 50, 1820, 1030).unwrap().source, Source::Region(0, [100, 50, 1820, 1030]));
        for (x, y, w, h) in [(101, 50, 1820, 1030), (0, 0, 15, 100), (0, 0, 100, 15), (0, 1000, 100, 100)] {
            assert_eq!(region(x, y, w, h).unwrap_err(), "Invalid request.");
        }
    }

    #[test]
    fn pause_spans_and_timeline() {
        let mut pause = Pause::default();
        assert!(!pause.set(false, 5));
        assert!(pause.set(true, 1000));
        assert!(!pause.set(true, 1100));
        assert!(pause.paused());
        // An open span counts up to the end of the range asked about.
        assert_eq!(pause.excluded(0, 1500), 500);
        assert!(pause.set(false, 2000));
        assert!(pause.set(true, 5000));
        assert!(pause.set(false, 5500));
        assert_eq!(pause.excluded(0, 10_000), 1500);
        assert_eq!(pause.excluded(1500, 5200), 500 + 200);
        assert_eq!(pause.excluded(2000, 5000), 0);
        // From the first frame at 800 ms: spans in video-start time, an open one is left out.
        assert_eq!(pause.since(800), [(200, 1200), (4200, 4700)]);
        assert_eq!(pause.since(1500), [(0, 500), (3500, 4000)]);
        pause.set(true, 9000);
        assert_eq!(pause.since(0).len(), 2);
        // Paused before the first frame: only the part after it counts.
        let mut early = Pause::default();
        early.set(true, 100);
        early.set(false, 600);
        assert_eq!(early.excluded(400, 1000), 200);
        assert_eq!(early.since(400), [(0, 200)]);
        assert!(early.since(700).is_empty());
    }

    #[test]
    fn paused_time_leaves_the_video_timeline() {
        let spans = [(1000, 2000), (5000, 5500)];
        assert_eq!(unpause(500, &spans), 500);
        assert_eq!(unpause(1500, &spans), 1000);
        assert_eq!(unpause(2000, &spans), 1000);
        assert_eq!(unpause(3000, &spans), 2000);
        assert_eq!(unpause(6000, &spans), 4500);
        assert_eq!(unpause(6000, &[]), 6000);
        // 100 ns ticks: a frame after 1.5 s of pause lands right after the one before it.
        assert_eq!(video_timestamp(10_000_000, 9_000_000, 0, None), 10_000_000);
        assert_eq!(video_timestamp(25_000_000, 9_000_000, 1500, Some(9_900_000)), 10_000_000);
        assert_eq!(video_timestamp(25_000_000, 9_000_000, 1500, Some(10_000_000)), 10_000_001);
        assert_eq!(video_timestamp(30_000_000, 9_000_000, 1500, Some(10_000_000)), 15_000_000);
    }

    #[test]
    fn stale_first_frame_starts_at_capture_time() {
        let start = 50_000_000;
        let first = video_timestamp(10_000_000, start, 0, None);
        assert_eq!(first, start);
        let next = video_timestamp(75_000_000, first, 1500, Some(first));
        assert_eq!(next - first, 10_000_000);
    }

    #[test]
    fn notes_validation() {
        let mut notes = Vec::new();
        let first = add_note(&mut notes, "  Look here \n", 5000).unwrap();
        assert_eq!(first, Note { id: 1, ms: 5000, text: "Look here".into() });
        let second = add_note(&mut notes, "Earlier", 1000).unwrap();
        assert_eq!(second.id, 2);
        // In time order, ids never reused after a delete.
        assert_eq!(notes.iter().map(|n| n.id).collect::<Vec<_>>(), [2, 1]);
        remove_note(&mut notes, 2).unwrap();
        assert_eq!(add_note(&mut notes, "Again", 0).unwrap().id, 2);
        let long = "x".repeat(MAX_NOTE_CHARS + 1);
        for bad in ["", "   \n\t", long.as_str()] {
            assert_eq!(add_note(&mut notes, bad, 0).unwrap_err(), "Invalid request.");
        }
        assert_eq!(notes.len(), 2);
        assert_eq!(remove_note(&mut notes, 9).unwrap_err(), "Invalid request.");
        assert_eq!(serde_json::to_value(&first).unwrap(), json!({"id": 1, "ms": 5000, "text": "Look here"}));
    }

    #[test]
    fn notes_join_the_timeline() {
        let a = frame(0, "start");
        let notes = [Note { id: 1, ms: 61_000, text: "second\nline".into() }, Note { id: 2, ms: 500, text: "first".into() }];
        let text = timeline_with_notes("x", 90_000, &[&a], &[], &[], &notes, "");
        assert!(text.contains("\"User note\" lines are notes the user typed while recording.\n\nNo speech transcript.\n"));
        assert!(text.ends_with("[0:00] Image 1 (start): 00000000.png\n[0:00] User note: first\n[1:01] User note: second line\n"));
        assert_eq!(timeline_with_notes("x", 0, &[&a], &[], &[], &[], ""), timeline("x", 0, &[&a], &[], &[], ""));
    }

    #[test]
    fn gate_silences_quiet_input_and_passes_sound() {
        let mut gate = Gate::new();
        let mut hiss = vec![0.005f32; 48_000 * 2];
        gate.process(&mut hiss);
        assert!(hiss[hiss.len() - 2000..].iter().all(|s| s.abs() < 1e-3));
        let mut speech = vec![0.3f32; 4800 * 2];
        gate.process(&mut speech);
        assert!(speech[400..].iter().all(|s| (s - 0.3).abs() < 0.01));
        // Stays open through a short pause between words, closes after a while.
        let mut gap = vec![0.001f32; 2400 * 2];
        gate.process(&mut gap);
        assert!(gap[0] > 0.0009);
        let mut quiet = vec![0.001f32; 48_000 * 2];
        gate.process(&mut quiet);
        assert!(quiet[quiet.len() - 2000..].iter().all(|s| s.abs() < 1e-4));
    }

    #[test]
    fn peaks_follow_gain_and_mute() {
        let queue: Queue = Arc::new(Mutex::new(VecDeque::from([0.1, -0.4, 0.2])));
        assert_eq!(drain_peak(&queue, 2.0, false), 0.8);
        assert!(queue.lock().unwrap().is_empty());
        queue.lock().unwrap().extend([0.9, -0.9]);
        assert_eq!(drain_peak(&queue, 3.0, false), 1.0);
        queue.lock().unwrap().push_back(0.9);
        assert_eq!(drain_peak(&queue, 1.0, true), 0.0);
        let meter = Meter::default();
        meter.put(0, 0.25);
        meter.put(0, 0.5);
        meter.put(0, 0.1);
        assert_eq!(f32::from_bits(meter.peak[0].load(Ordering::Relaxed)), 0.5);
        assert_eq!(meter.peak[1].load(Ordering::Relaxed), 0);
    }

    #[test]
    fn recording_folder_setting() {
        let dir = std::env::temp_dir().join(format!("frugal-recorder-folder-{}", std::process::id()));
        let file = dir.join("settings").join("recorder.json");
        assert_eq!(saved_folder(&file), None);
        let chosen = dir.join("videos").join("deck");
        assert_eq!(save_folder(&file, chosen.to_str().unwrap()).unwrap(), chosen);
        assert!(chosen.is_dir());
        assert_eq!(saved_folder(&file), Some(chosen.clone()));
        // Other settings in the file stay.
        fs::write(&file, json!({"other": 1, "folder": "x"}).to_string()).unwrap();
        save_folder(&file, chosen.to_str().unwrap()).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["other"], 1);
        let up = format!("{}\\..\\up", chosen.display());
        for bad in ["", "videos", "..\\x", "\\x", up.as_str()] {
            assert_eq!(save_folder(&file, bad).unwrap_err(), "Invalid request.", "{bad}");
        }
        fs::write(&file, json!({"folder": "relative"}).to_string()).unwrap();
        assert_eq!(saved_folder(&file), None);
        let blocker = dir.join("blocker");
        fs::write(&blocker, "").unwrap();
        assert!(save_folder(&file, blocker.join("inside").to_str().unwrap()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn target_rects() {
        let monitor = |i: usize| if i == 0 { ((0, 0), (1920, 1080)) } else { ((-2560, 100), (2560, 1440)) };
        let window = |hwnd: isize| if hwnd == 42 { Ok(((300, -20), (800, 600))) } else { Err("gone".to_owned()) };
        let rect = |source: Source| rect_of(&source, monitor, window);
        assert_eq!(rect(Source::Monitor(1)).unwrap(), json!({"x": -2560, "y": 100, "w": 2560, "h": 1440}));
        assert_eq!(rect(Source::Window(42)).unwrap(), json!({"x": 300, "y": -20, "w": 800, "h": 600}));
        assert_eq!(rect(Source::Region(1, [10, 20, 300, 200])).unwrap(), json!({"x": -2550, "y": 120, "w": 300, "h": 200}));
        assert_eq!(rect(Source::Window(7)).unwrap_err(), "gone");
    }

    #[test]
    fn key_frame_reasons() {
        assert_eq!(key_reason(true, true, 0, 99.0), Some("start"));
        assert_eq!(key_reason(false, true, 600, 0.0), Some("click"));
        assert_eq!(key_reason(false, false, 999, 50.0), None);
        assert_eq!(key_reason(false, false, 1000, 10.5), Some("change"));
        assert_eq!(key_reason(false, false, 9999, 10.0), None);
        assert_eq!(key_reason(false, false, 10_000, 0.0), Some("interval"));
    }

    // BGRA of top-down (x, y) in a bottom-to-top image.
    fn pixel(bgra: &[u8], (w, h): (usize, usize), x: usize, y: usize) -> [u8; 4] {
        let i = ((h - 1 - y) * w + x) * 4;
        bgra[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn pointer_records_presses() {
        let mut p = Pointer { pos: (500, 300), origin: (100, 50), ..Pointer::default() };
        assert!(!p.update(None, 10));
        assert_eq!(p.active, None);
        assert!(p.update(Some("left"), 20));
        p.pos = (700, 301);
        assert!(!p.update(Some("left"), 35));
        assert!(!p.update(None, 50));
        assert_eq!(p.active, Some(50));
        assert!(p.press.is_none());
        assert_eq!(p.recent, [Press { button: "left", at: (500, 300), ms: 20 }]);
        assert!(p.update(Some("right"), 600));
        assert_eq!(p.recent.len(), 1);
        let events = click_events(&p.events, 15, 1);
        assert_eq!(events[0], ClickEvent { ms: 5, button: "left", x: 200, y: 125, up_ms: 35, up_x: 300, up_y: 125, origin: (100, 50) });
        assert_eq!((events[1].ms, events[1].button, events[1].up_ms), (585, "right", 585));
        assert_eq!(serde_json::to_value(&events[0]).unwrap(), json!({"ms": 5, "button": "left", "x": 200, "y": 125, "up_ms": 35, "up_x": 300, "up_y": 125}));
    }

    #[test]
    fn gains_parsed() {
        let base = json!({"kind": "monitor", "monitor": 0, "mic": true, "system": true, "fps": 30, "height": 1080});
        let with = |key: &str, value: Value| { let mut o = base.clone(); o[key] = value; parse_options(&o, &[(1920, 1080)], |_| false) };
        let plain = parse_options(&base, &[(1920, 1080)], |_| false).unwrap();
        assert_eq!((plain.mic_gain, plain.system_gain), (1.0, 1.0));
        assert_eq!(with("micGain", json!(2.5)).unwrap().mic_gain, 2.5);
        assert_eq!(with("systemGain", json!(3)).unwrap().system_gain, 3.0);
        for (key, value) in [("micGain", json!(4.0)), ("systemGain", json!(4.0)), ("micGain", json!(0.5)), ("systemGain", json!("2"))] {
            assert_eq!(with(key, value).unwrap_err(), "Invalid request.", "{key}");
        }
    }

    #[test]
    fn drawing_is_bottom_to_top() {
        let size = (3, 2);
        let mut bgra = vec![0u8; 3 * 2 * 4];
        blend(&mut bgra, size, 0, 0, [200, 100, 50], 1.0);
        blend(&mut bgra, size, 2, 1, [200, 100, 50], 0.5);
        blend(&mut bgra, size, 3, 0, [255; 3], 1.0);
        blend(&mut bgra, size, -1, 0, [255; 3], 1.0);
        assert_eq!(&bgra[12..16], &[50, 100, 200, 0]);
        assert_eq!(&bgra[8..12], &[25, 50, 100, 0]);
        assert_eq!(bgra.iter().map(|&b| u32::from(b)).sum::<u32>(), 350 + 175);
    }

    #[test]
    fn ring_and_rect() {
        let size = (40, 40);
        let mut bgra = vec![0u8; 40 * 40 * 4];
        ring(&mut bgra, size, (20, 10), 8.0, 2.0, [245, 184, 61], 1.0);
        assert_eq!(pixel(&bgra, size, 28, 10), [61, 184, 245, 0]);
        assert_eq!(pixel(&bgra, size, 20, 2), [61, 184, 245, 0]);
        assert_eq!(pixel(&bgra, size, 20, 10), [0; 4]);
        assert_eq!(pixel(&bgra, size, 20, 30), [0; 4]);
        let mut bgra = vec![0u8; 40 * 40 * 4];
        rect(&mut bgra, size, (30, 35), (10, 5), 2, [100, 200, 0], 1.0, 0.5);
        assert_eq!(pixel(&bgra, size, 10, 5), [0, 200, 100, 0]);
        assert_eq!(pixel(&bgra, size, 29, 34), [0, 200, 100, 0]);
        assert_eq!(pixel(&bgra, size, 20, 20), [0, 100, 50, 0]);
        assert_eq!(pixel(&bgra, size, 9, 20), [0; 4]);
        rect(&mut bgra, size, (-50, -50), (100, 100), 2, [1, 1, 1], 1.0, 1.0);
    }

    #[test]
    fn zoom_math() {
        assert_eq!(smooth(1.0, 2.0, 0.0, 0.25), 1.0);
        assert!((smooth(0.0, 1.0, 0.25, 0.25) - (1.0 - (-1.0f32).exp())).abs() < 1e-6);
        assert!((smooth(1.0, 2.0, 10.0, 0.25) - 2.0).abs() < 1e-6);
        assert_eq!(clamp_center(0.0, 100.0, 2.0), 25.0);
        assert_eq!(clamp_center(100.0, 100.0, 2.0), 75.0);
        assert_eq!(clamp_center(60.0, 100.0, 2.0), 60.0);
        assert_eq!(clamp_center(10.0, 100.0, 1.0), 50.0);
        let size = (4, 4);
        let mut src = vec![0u8; 4 * 4 * 4];
        for y in 0..4 { for x in 0..4 { let i = ((3 - y) * 4 + x) * 4; src[i] = x as u8 * 20; src[i + 1] = y as u8 * 20; src[i + 3] = 255; } }
        let mut out = vec![0u8; src.len()];
        zoom_frame(&src, &mut out, size, 1.0, (2.0, 2.0));
        assert_eq!(out, src);
        zoom_frame(&src, &mut out, size, 2.0, (2.0, 2.0));
        assert_eq!(pixel(&out, size, 0, 0), [15, 15, 0, 255]);
        assert_eq!(pixel(&out, size, 3, 0), [45, 15, 0, 255]);
        assert_eq!(pixel(&out, size, 0, 3), [15, 45, 0, 255]);
    }

    #[test]
    #[ignore]
    fn zoom_bench() {
        let size = (1920, 1080);
        let src: Vec<u8> = (0..size.0 * size.1 * 4).map(|i| (i * 7 % 251) as u8).collect();
        let (mut buffer, mut copy) = (src.clone(), src.clone());
        let t = std::time::Instant::now();
        for i in 0..30 {
            buffer.clone_from(&src);
            ring(&mut buffer, size, (900, 500), 20.0, 2.0, [245, 184, 61], 0.5);
            zoom_frame(&buffer, &mut copy, size, 1.02 + i as f32 / 30.0, (960.0, 540.0));
            std::mem::swap(&mut buffer, &mut copy);
        }
        println!("overlay+zoom: {:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / 30.0);
    }
}
