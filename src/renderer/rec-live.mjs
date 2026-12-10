// Deck Rec while it records: windows of its own over the screen, each transparent and always on top. rec-frame draws the
// frame and the countdown, rec-ink the pen and the spotlight, rec-cam the camera bubble, and rec-bar the floating bar,
// which turns into the done card when the recording stops. Deck Rec (rec.mjs) keeps the one session they draw and sends
// all of it as 'rec-session' whenever it changes; a window asks for it with 'rec-ready' when it loads and sends its
// buttons back as 'rec-action'. This module is what they share, and what rec.mjs uses to place them.
import { loadLocale, applyI18n, currentLanguage, t } from './i18n.mjs';
import { initTooltips } from './tips.mjs';

export const tauri = window.__TAURI__;
// Commands answer {error} when they fail; a rejected call (a missing command, a refused permission) takes the same shape.
export const invoke = (command, args) => tauri.core.invoke(command, args).catch((error) => ({ error: String(error) }));
export const $ = (id) => document.getElementById(id);
export const act = (action, details = {}) => tauri.event.emitTo('rec', 'rec-action', { ...details, action }).catch(() => {});

const two = (n) => String(n).padStart(2, '0');
export const clock = (ms) => `${two(Math.floor(ms / 60000))}:${two(Math.floor(ms / 1000) % 60)}`;
// The recorded time: `ms` as of `at` (Date.now(), the same clock in every window), going on while it records.
export const elapsed = (live) => (live?.ms ?? 0) + (live?.phase === 'recording' ? Date.now() - live.at : 0);
const decimal = new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 });
export const sizeText = (bytes) => (bytes >= 1e9 ? t('voice.size-gb', { size: decimal.format(bytes / 1e9) }) : t('voice.size-mb', { size: decimal.format(bytes / 1e6) }));

export function spaceText(bytes, seconds, height) {
  const space = t('rec.space.free', { size: sizeText(bytes) });
  if (seconds == null) return space;
  const hours = seconds >= 3600;
  const duration = new Intl.NumberFormat(currentLanguage(), {
    style: 'unit', unit: hours ? 'hour' : 'minute', unitDisplay: 'narrow', maximumFractionDigits: hours ? 1 : 0,
  }).format(seconds / (hours ? 3600 : 60));
  return t('rec.space.estimate', { space, duration, quality: height ? `${height}p` : t('rec.quality.original') });
}

// The mixer's scale puts -60, -40, -20, -10 and 0 dB evenly apart; the meters follow it.
const STOPS = [[-60, 0], [-40, 0.25], [-20, 0.5], [-10, 0.75], [0, 1]];
export function meterPosition(level) {
  const db = 20 * Math.log10(Math.max(level, 1e-6));
  const upper = STOPS.findIndex(([stop]) => db <= stop);
  if (upper <= 0) return upper === 0 ? 0 : 1;
  const [[d0, p0], [d1, p1]] = [STOPS[upper - 1], STOPS[upper]];
  return p0 + ((p1 - p0) * (db - d0)) / (d1 - d0);
}
// A .lvl's four bars at a meter position from 0 to 1.
export function paintLvl(lvl, position) {
  lvl.querySelectorAll('i').forEach((bar, i) => {
    bar.style.height = `${Math.max(20, position * [60, 100, 80, 50][i])}%`;
  });
}

// The camera window's room around the bubble for its shadow, in CSS pixels: rec.css insets the bubble by --space-md.
export const CAM_PAD = 16;
// Window rectangles in physical pixels on a screen ({x, y, w, h, sf, work}) for content of w × h CSS pixels: the bar at
// the top center, the preview's 4% down, and the done card at the bottom right of the work area, the preview's 3% and 4% in.
const physical = (n, sf) => Math.max(1, Math.round(n * sf));
export function barRect(display, w, h) {
  const { work, sf } = display;
  const [width, height] = [Math.min(work.w, physical(w, sf)), Math.min(work.h, physical(h, sf))];
  return { x: Math.round(work.x + (work.w - width) / 2), y: Math.min(work.y + work.h - height, Math.round(work.y + work.h * 0.04)), w: width, h: height };
}
export function cardRect(display, w, h) {
  const { work, sf } = display;
  const [width, height] = [physical(w, sf), physical(h, sf)];
  return { x: Math.round(work.x + work.w * 0.97 - width), y: Math.round(work.y + work.h * 0.96 - height), w: width, h: height };
}

// The frame window covers only the target's visible portion on its recording monitor.
export function frameRect(display, target) {
  const x = Math.max(display.x, target.x);
  const y = Math.max(display.y, target.y);
  const w = Math.min(display.x + display.w, target.x + target.w) - x;
  const h = Math.min(display.y + display.h, target.y + target.h) - y;
  return w > 0 && h > 0 ? { x, y, w, h } : null;
}

const virtualCamera = /virtual|obs|manycam|snap camera|splitcam|xsplit|droidcam|iriun|epoccam|vcam|mmhmm|nvidia broadcast/i;
export async function cameraInputs() {
  const devices = await navigator.mediaDevices.enumerateDevices().catch(() => []);
  return devices.filter((device) => device.kind === 'videoinput')
    .sort((a, b) => cameraPriority(a) - cameraPriority(b));
}
const cameraPriority = ({ label }) => !label ? 1 : virtualCamera.test(label) ? 2 : 0;

// `migrate` gets the physical camera opened in place of a saved virtual one.
export async function openCamera(device, current, migrate) {
  const open = (id) => navigator.mediaDevices.getUserMedia({ video: id ? { deviceId: { exact: id } } : true });
  const physicalId = (inputs) => inputs.find((camera) => camera.deviceId && cameraPriority(camera) === 0)?.deviceId;
  const savedVirtual = (inputs) => inputs.some((camera) => camera.deviceId === device && cameraPriority(camera) === 2);
  const replaceVirtual = async (id) => {
    const stream = await open(id);
    if (current()) migrate?.(id);
    return stream;
  };

  let inputs = await cameraInputs();
  if (!current()) return null;
  const preferred = physicalId(inputs);
  const wasVirtual = device && savedVirtual(inputs);
  if (preferred && wasVirtual) return replaceVirtual(preferred);

  let stream;
  if (device) {
    try {
      stream = await open(device);
    } catch (error) {
      // A saved device can be unplugged, or hidden from enumeration until the camera permission is granted.
      if (error.name !== 'NotFoundError' && error.name !== 'OverconstrainedError') throw error;
    }
    if (!stream) inputs = await cameraInputs();
  }
  const physical = physicalId(inputs);
  if (!stream && physical) {
    if (!current()) return null;
    return wasVirtual || (device && savedVirtual(inputs)) ? replaceVirtual(physical) : open(physical);
  }

  // WebView2 may hide labels and other devices until the first camera is open.
  if (!current()) return stream ?? null;
  const openedSaved = Boolean(stream);
  stream ??= await open();
  const track = stream.getVideoTracks()[0];
  if (openedSaved && cameraPriority(track) === 0 && !wasVirtual) return stream;
  const discovered = await cameraInputs();
  const id = physicalId(discovered);
  const replaceSaved = openedSaved && (wasVirtual || cameraPriority(track) === 2 || savedVirtual(discovered));
  if (current() && id && (!openedSaved || replaceSaved) && id !== track.getSettings().deviceId) {
    stream.getTracks().forEach((track) => track.stop());
    return replaceSaved ? replaceVirtual(id) : open(id);
  }
  return stream;
}
// The camera window: a bubble of `size` CSS pixels in its corner of the target, the preview's 3% and 5% in.
export function camRect({ sf }, target, pos, size) {
  const [bubble, pad] = [physical(size, sf), Math.round(CAM_PAD * sf)];
  const [dx, dy] = [Math.round(target.w * 0.03), Math.round(target.h * 0.05)];
  const x = pos[1] === 'l' ? target.x + dx : target.x + target.w - dx - bubble;
  const y = pos[0] === 't' ? target.y + dy : target.y + target.h - dy - bubble;
  return { x: x - pad, y: y - pad, w: bubble + 2 * pad, h: bubble + 2 * pad };
}

// The frame image as a data URL, for the frame window, which cannot read files. It lives in IndexedDB because the
// main window copies all of localStorage to ui.json.
function frameStore(mode, work) {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open('deck-rec', 1);
    open.onupgradeneeded = () => open.result.createObjectStore('files');
    open.onerror = () => reject(open.error);
    open.onsuccess = () => {
      const request = work(open.result.transaction('files', mode).objectStore('files'));
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
      open.result.close();
    };
  });
}
export const saveFrameImage = (url) => frameStore('readwrite', (store) => store.put(url, 'frame'));
export const frameImage = () => frameStore('readonly', (store) => store.get('frame'));
export const imageFrame = (style) => style === 'image' || style === 'example';
export const FULL_FRAME = { x: 0.5, y: 0.5, w: 1, h: 1, rotation: 0, opacity: 1 };
const clamp = (value, min, max) => Math.min(Math.max(value, min), max);

// Center and size are fractions of the target. Rotation is in turns.
export function fitFramePlacement(placement, width, height) {
  const { x, y, w, h, rotation, opacity } = placement;
  const angle = rotation * 2 * Math.PI;
  const cos = Math.abs(Math.cos(angle));
  const sin = Math.abs(Math.sin(angle));
  const halfW = (w * cos + h * height / width * sin) / 2;
  const halfH = (h * cos + w * width / height * sin) / 2;
  const scale = Math.min(1, 0.5 / halfW, 0.5 / halfH);
  const dx = halfW * scale, dy = halfH * scale;
  return { x: clamp(x, dx, 1 - dx), y: clamp(y, dy, 1 - dy), w: w * scale, h: h * scale, rotation, opacity };
}

export function paintFrameImage(element, { style, image, imageAt, placements }, target, visible = target) {
  element.hidden = !imageFrame(style) || !visible?.w || !visible.h;
  if (element.hidden) return;
  const { x, y, w, h, rotation, opacity } = fitFramePlacement(placements?.[style] ?? FULL_FRAME, target.w, target.h);
  Object.assign(element.style, {
    left: `${(target.x - visible.x + (x - w / 2) * target.w) / visible.w * 100}%`,
    top: `${(target.y - visible.y + (y - h / 2) * target.h) / visible.h * 100}%`,
    width: `${w * target.w / visible.w * 100}%`,
    height: `${h * target.h / visible.h * 100}%`,
    rotate: `${rotation}turn`,
  });
  element.firstElementChild.style.opacity = opacity;

  const key = style === 'image' ? JSON.stringify([image, imageAt]) : 'example';
  if (element.dataset.image === key) return;
  element.dataset.image = key;
  element.toggleAttribute('data-example', true);
  if (style === 'example') return;
  frameImage().then((url) => {
    if (url && element.dataset.image === key) {
      element.querySelector('img').src = url;
      element.removeAttribute('data-example');
    }
  }).catch(() => {});
}

// An overlay page: its strings and tooltips, and the language, which reloads it like Deck Rec.
export async function startPage() {
  await loadLocale();
  applyI18n();
  if ($('tooltip')) initTooltips($('tooltip'));
  addEventListener('storage', (event) => {
    if (event.key === 'language') location.reload();
  });
}
// Draws every session Deck Rec sends, from the one it has now. Listening as this window's label gets each one once.
export async function joinSession(draw) {
  const { label } = tauri.window.getCurrentWindow();
  await tauri.event.listen('rec-session', ({ payload }) => payload && draw(payload), { target: label });
  await tauri.event.emitTo('rec', 'rec-ready', { label });
}
