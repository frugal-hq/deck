// Deck Snap: its own window (snap.html), opened by the main window's screenshot button and, while Deck Snap is on in
// Settings, by Alt+Shift+S from any app (snap.rs). One window, three views: the launcher, the picker over a frozen
// screen (a region, a window or the whole screen), and the editor: the image and what to do with it. The options persist
// in localStorage 'deckSnap'.
// The annotation editor (snap-editor.mjs) draws on #snap-canvas: every action exports what it shows. A 'snap-image' event
// on it brings each new capture ({image: ImageBitmap, width, height, kind}); after each edit, a 'snap-edited' event makes
// the next Copy, Save, Send or Extract text read it again.
import { loadLocale, applyI18n, t, tp, currentLanguage } from './i18n.mjs';
import { infoIcons, initTooltips } from './tips.mjs';
import { initEditor, layoutSize } from './snap-editor.mjs';

// Pure: no page and no Tauri from here to "Page:"; test/snap.check.mjs runs this part on its own.
const MODES = ['region', 'window', 'screen'];
const DELAYS = [0, 3, 5, 10];
const AFTER = ['editor', 'copy', 'send'];
// The launcher in logical pixels, the size snap.rs builds the window at.
const LAUNCHER = { width: 640, height: 400 };
// A drag under this many image pixels across is a click, not a region.
const MIN_REGION = 4;

// The saved options, each checked; anything else is its default.
function options(saved) {
  const s = saved !== null && typeof saved === 'object' ? saved : {};
  return {
    mode: MODES.includes(s.mode) ? s.mode : 'region',
    delay: DELAYS.includes(s.delay) ? s.delay : 0,
    cursor: s.cursor === true,
    after: AFTER.includes(s.after) ? s.after : 'editor',
    monitor: Number.isInteger(s.monitor) && s.monitor >= 0 ? s.monitor : 0,
  };
}

// The rectangle between two points, in whole image pixels inside width × height.
function selection(a, b, width, height) {
  const inside = (value, max) => Math.min(Math.max(value, 0), max);
  const x = Math.floor(inside(Math.min(a.x, b.x), width));
  const y = Math.floor(inside(Math.min(a.y, b.y), height));
  return { x, y, w: Math.ceil(inside(Math.max(a.x, b.x), width)) - x, h: Math.ceil(inside(Math.max(a.y, b.y), height)) - y };
}

// The topmost window under a point: snap_windows lists them from the top down, in screen pixels.
function windowAt(windows, x, y) {
  return windows.find((w) => x >= w.x && x < w.x + w.w && y >= w.y && y < w.y + w.h) ?? null;
}

// The part of a rectangle inside width × height, or null.
function clip({ x, y, w, h }, width, height) {
  const [left, top, right, bottom] = [Math.max(x, 0), Math.max(y, 0), Math.min(x + w, width), Math.min(y + h, height)];
  return right > left && bottom > top ? { x: left, y: top, w: right - left, h: bottom - top } : null;
}

// The editor window in logical pixels: the image at 100% plus the chrome around it (bar, footer, stage and monitor
// padding), at least 760 × 520, inside the work area.
function editorSize(width, height, ratio, work) {
  const fit = (size, room, min, max) => Math.round(Math.max(Math.min(size / ratio + room, max), Math.min(min, max)));
  return { width: fit(width, 64, 760, work.width - 48), height: fit(height, 46 + 65 + 32 + 124, 520, work.height - 48) };
}

// A file size in kB under a megabyte, else in MB, the language's way.
function bytesText(bytes, language) {
  const [unit, value, digits] = bytes < 1e6 ? ['kilobyte', bytes / 1e3, 0] : ['megabyte', bytes / 1e6, 1];
  return new Intl.NumberFormat(language, { style: 'unit', unit, maximumFractionDigits: digits }).format(value);
}

// How long ago, by the minute; justNow under one.
function ago(ms, language, justNow) {
  const minutes = Math.floor(ms / 60000);
  if (minutes < 1) return justNow;
  const format = new Intl.RelativeTimeFormat(language, { numeric: 'auto' });
  return minutes < 60 ? format.format(-minutes, 'minute') : format.format(-Math.floor(minutes / 60), 'hour');
}

const hex = (r, g, b) => `#${[r, g, b].map((value) => value.toString(16).padStart(2, '0')).join('').toUpperCase()}`;

// The loupe (w × h) beside the pointer, on its other side near the right and bottom edges.
function beside(x, y, width, height, [w, h] = [116, 142], gap = 18) {
  return { left: x + gap + w > width ? x - gap - w : x + gap, top: y + gap + h > height ? y - gap - h : y + gap };
}

// Page: the window itself.
const tauri = window.__TAURI__;
// Commands answer {error} when they fail; a rejected call (a missing command, a refused permission) takes the same shape.
const invoke = (command, args) => tauri.core.invoke(command, args).catch((error) => ({ error: String(error) }));
const $ = (id) => document.getElementById(id);
const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];

// The hotkey opens this window hidden and asks for a capture, maybe before the page is ready: it runs once it is.
let ready = false;
let startAsked = false;
tauri.event.listen('snap-start', () => {
  if (ready) startCapture();
  else startAsked = true;
});
// The main window's answer to Send to chat.
let answer = null;
tauri.event.listen('snap-sent', ({ payload }) => answer?.(payload ?? {}));

await loadLocale();
applyI18n();
infoIcons();
for (const label of $$('[data-sec]')) label.lastChild.textContent = t('rec.seconds', { count: Number(label.dataset.sec) });
document.title = t('settings.snap.title');
initTooltips($('tooltip'));
// The language is the main window's setting, which reloads it when it changes; Deck Snap follows.
addEventListener('storage', (event) => {
  if (event.key === 'language') location.reload();
});

function stored() {
  try {
    return JSON.parse(localStorage.getItem('deckSnap'));
  } catch {
    return null;
  }
}
const s = options(stored());
const save = () => localStorage.setItem('deckSnap', JSON.stringify(s));

const MODE_NAMES = { region: 'snap.mode.region', window: 'recorder.source.window', screen: 'snap.mode.screen' };
const CAPTURE_LABELS = { region: 'snap.capture.region', window: 'snap.capture.window', screen: 'snap.capture.screen' };
const PICK_LABELS = { region: 'snap.pick.region', window: 'snap.pick.window', screen: 'snap.pick.screen' };
const STATES = { result: 'rec.ready', loading: 'snap.state.reading', empty: 'snap.state.empty', error: 'snap.state.failed' };
const VIEWS = { launch: $('launch'), pick: $('pick'), edit: $('editor') };
const SVG = 'http://www.w3.org/2000/svg';
const canvas = $('snap-canvas');
const editor = $('editor');
const pickView = $('pick');

let view = 'launch';
// Whether the window shows: false until snap_open or a view shows it, and again once closed.
let shown = false;
// A capture is being taken; the picker is taking its window or crop.
let busy = false;
let committing = false;
// Where Esc and Cancel in the picker go back to: 'launch', 'edit', or null to hide (a capture from the hotkey).
let back = null;
// The launcher's footer line until the next capture: an error.
let message = null;
let folder = null;
let monitors = null;
// The frozen screen while picking: snap_capture's answer with its image, blob, url and pixels (a 2D context).
let frozen = null;
let windows = null;
let hover = null;
let region = null;
let drag = null;
let pickError = null;
// The picture in the editor: {image, kind, at, rev, blob, base64, encoding, saved: {path, folder}, written}.
let picture = null;
// The footer's line after Copy text or Send to chat in Extract text, for a few seconds.
let note = null;
let noteTimer = 0;
let lines = 0;
let toastTimer = 0;
let sizeTimer = 0;

const windowAction = (action) => invoke('window_action', { action });
const short = (path) => path.split(/[\\/]/).filter(Boolean).slice(-2).join('\\');
const errorText = (error) => error?.message ?? String(error);
const check = (name, value) => {
  for (const input of $$(`input[name="${name}"]`)) input.checked = input.value === String(value);
};
const bytes = (base64) => Uint8Array.fromBase64?.(base64) ?? Uint8Array.from(atob(base64), (char) => char.charCodeAt(0));

function base64Of(blob) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result.slice(reader.result.indexOf(',') + 1));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

// A base64 PNG from snap_capture as {blob, base64, image}; null when it cannot be read.
async function decode(base64) {
  try {
    const blob = new Blob([bytes(base64)], { type: 'image/png' });
    return { blob, base64, image: await createImageBitmap(blob) };
  } catch {
    return null;
  }
}

function setView(name) {
  view = name;
  for (const [key, element] of Object.entries(VIEWS)) element.hidden = key !== name;
}

// Shows a view and places the window for it: over the frozen screen, or at the launcher's or the editor's size.
async function place(name) {
  shown = true;
  setView(name);
  const work = { width: screen.availWidth, height: screen.availHeight };
  const args = name === 'pick'
    ? { rect: { x: frozen.x, y: frozen.y, w: frozen.width, h: frozen.height } }
    : { size: name === 'edit' ? layoutSize(editorSize(picture.image.width, picture.image.height, devicePixelRatio, work), annotations.layout(), work) : LAUNCHER };
  const result = await invoke('snap_view', args);
  if (result?.error) report(result.error);
}

// An error where it shows: in the editor's toast, the picker's toolbar or the launcher's footer.
function report(text) {
  if (view === 'edit') toast(text, { bad: true });
  else if (view === 'pick') {
    pickError = text;
    drawPick();
  } else {
    message = text;
    drawLaunch();
  }
}

// Hides the window; it opens as the launcher next time.
async function close() {
  await windowAction('hide');
  shown = false;
  if (frozen) leavePick();
  closeText();
  $('toast').hidden = true;
  picture?.image.close();
  picture = null;
  canvas.width = canvas.height = 0;
  annotations.reset();
  setView('launch');
  drawLaunch();
}
// Shown again after Close (snap_open from the toolbar): back at the launcher's size.
addEventListener('focus', () => {
  if (!shown && !busy && view === 'launch') place('launch');
});

// ---------- Launcher ----------
function drawLaunch() {
  check('mode', s.mode);
  check('delay', s.delay);
  $('cursor').checked = s.cursor;
  $('after').value = s.after;
  $('targets').dataset.kind = s.mode;
  for (const button of $$('#map button')) button.setAttribute('aria-pressed', String(Number(button.dataset.monitor) === s.monitor));
  const monitor = monitors?.[s.monitor];
  $('monitor-name').textContent = monitors ? (monitor ? t('rec.screen.name', { n: s.monitor + 1 }) : '') : t('common.loading');
  $('monitor-size').textContent = monitor ? `${monitor.width}×${monitor.height}` : '';
  $('capture-label').textContent = t(CAPTURE_LABELS[s.mode]);
  $('capture').disabled = busy;
  $('launch-status').dataset.s = message ? 'error' : 'result';
  $('launch-state').textContent = t(message ? 'snap.state.failed' : 'rec.ready');
  const summary = $('launch-summary');
  summary.textContent = message ?? ['PNG', folder && short(folder)].filter(Boolean).join(' · ');
  if (message) summary.dataset.tip = message;
  else delete summary.dataset.tip;
}

// The screens side by side, scaled into the map and aligned at the bottom, as in Deck Rec.
function drawMap() {
  const [width, height, gap] = [84, 26, 3];
  if (!monitors.length) return $('map').replaceChildren();
  const scale = Math.min((width - gap * (monitors.length - 1)) / monitors.reduce((sum, monitor) => sum + monitor.width, 0), height / Math.max(...monitors.map((monitor) => monitor.height)));
  let left = 0;
  $('map').replaceChildren(...monitors.map((monitor) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.textContent = String(monitor.index + 1);
    const [w, h] = [Math.round(monitor.width * scale), Math.round(monitor.height * scale)];
    Object.assign(button.style, { inset: `${height - h}px auto auto ${Math.round(left)}px`, width: `${w}px`, height: `${h}px` });
    left += monitor.width * scale + gap;
    button.dataset.monitor = monitor.index;
    button.setAttribute('aria-label', t('rec.screen.name', { n: monitor.index + 1 }));
    button.dataset.tip = t('rec.screen.tip', { n: monitor.index + 1, size: `${monitor.width}×${monitor.height}` });
    return button;
  }));
}

async function loadMonitors() {
  const result = await invoke('recorder_sources');
  if (result.error) message = t('recorder.sources-failed', { error: result.error });
  monitors = result.monitors ?? [];
  if (!monitors[s.monitor]) s.monitor = 0;
  drawMap();
  drawLaunch();
}

async function loadFolder() {
  const result = await invoke('snap_folder');
  if (result.error) return report(t('rec.folder.failed', { error: result.error }));
  folder = result.folder;
  drawFolder();
}

function drawFolder() {
  const button = $('folder');
  button.replaceChildren(button.querySelector('svg'), Object.assign(document.createElement('span'), { className: 'opt__path', textContent: folder ? short(folder) : '' }));
  button.dataset.tip = [t('rec.folder.change'), folder].filter(Boolean).join('\n');
  $('save').dataset.tip = t('snap.save.tip', { folder: folder ? short(folder) : '' });
  drawLaunch();
}

// Deck Rec's folder change: a folder picker, then snap_set_folder. Whether it changed.
async function chooseFolder() {
  const picked = await invoke('plugin:dialog|open', { options: { directory: true, defaultPath: folder ?? undefined } });
  const result = typeof picked === 'string' ? await invoke('snap_set_folder', { folder: picked }) : picked;
  if (result?.error) report(t('rec.folder.failed', { error: result.error }));
  if (typeof picked !== 'string' || result.error) return false;
  folder = result.folder ?? picked;
  // A file saved before is in the old folder: the next save makes a new one.
  if (picture) Object.assign(picture, { saved: null, written: false });
  drawFolder();
  return true;
}

$('launch').addEventListener('change', (event) => {
  const input = event.target;
  if (input.name === 'mode') s.mode = input.value;
  else if (input.name === 'delay') s.delay = Number(input.value);
  else if (input.id === 'cursor') s.cursor = input.checked;
  else if (input.id === 'after') s.after = input.value;
  else return;
  save();
  drawLaunch();
});
$('map').onclick = (event) => {
  const button = event.target.closest('button');
  if (!button) return;
  s.monitor = Number(button.dataset.monitor);
  save();
  drawLaunch();
};
$('folder').onclick = () => chooseFolder();
$('capture').onclick = () => startCapture(true);

// ---------- Capture ----------
// The screen under the pointer (or the launcher's screen) frozen to pick from; a whole screen goes straight to the editor.
async function startCapture(fromLauncher = false) {
  if (busy) return;
  // Alt+F4 hides the window and leaves the picker open: asking again brings it back.
  if (view === 'pick') return place('pick');
  busy = true;
  message = null;
  back = shown ? view : null;
  drawLaunch();
  if (fromLauncher && s.delay) {
    await windowAction('hide');
    await new Promise((resolve) => setTimeout(resolve, s.delay * 1000));
  }
  const screenOf = fromLauncher && s.mode === 'screen' && monitors?.[s.monitor] ? { monitor: s.monitor } : {};
  const result = await invoke('snap_capture', { options: { kind: 'monitor', ...screenOf, cursor: s.cursor, hide: true } });
  const shot = result.error ? null : await decode(result.png);
  busy = false;
  drawLaunch();
  if (!shot) return failed(result.error ? t('snap.capture.failed', { error: result.error }) : t('snap.image-failed'));
  if (s.mode === 'screen') return openEditor(shot.image, 'screen', shot);
  openPicker(result, shot);
}

// A capture that did not work shows the window again with why.
async function failed(text) {
  if (back === 'edit' && picture) {
    await place('edit');
    toast(text, { bad: true });
  } else {
    message = text;
    await place('launch');
    drawLaunch();
  }
}

// ---------- Picker ----------
async function openPicker(result, shot) {
  const pixels = Object.assign(document.createElement('canvas'), { width: shot.image.width, height: shot.image.height }).getContext('2d', { willReadFrequently: true });
  pixels.drawImage(shot.image, 0, 0);
  const cross = getComputedStyle($('loupe')).getPropertyValue('--loupe-cross');
  frozen = { ...result, ...shot, pixels, cross, url: URL.createObjectURL(shot.blob) };
  region = hover = windows = pickError = null;
  for (const id of ['cross-x', 'cross-y', 'loupe']) $(id).hidden = true;
  $('deskbar').removeAttribute('style');
  const image = $('frozen');
  image.src = frozen.url;
  await image.decode().catch(() => {});
  if (s.mode === 'window') loadWindows();
  drawPick();
  await place('pick');
}

function leavePick(keep = false) {
  URL.revokeObjectURL(frozen.url);
  if (!keep) frozen.image.close();
  $('frozen').removeAttribute('src');
  frozen = region = hover = windows = drag = null;
}

async function loadWindows() {
  const asked = frozen;
  const result = await invoke('snap_windows');
  if (frozen !== asked) return;
  if (result.error) pickError = t('recorder.sources-failed', { error: result.error });
  windows = result.windows ?? [];
  drawPick();
}

// What Capture takes now, in image pixels.
function picked() {
  if (s.mode === 'screen') return { x: 0, y: 0, w: frozen.width, h: frozen.height };
  if (s.mode === 'window') return hover && clip({ x: hover.x - frozen.x, y: hover.y - frozen.y, w: hover.w, h: hover.h }, frozen.width, frozen.height);
  return region;
}

function drawPick() {
  if (!frozen) return;
  pickView.dataset.mode = s.mode;
  for (const button of $$('#deskbar button[data-mode]')) button.setAttribute('aria-pressed', String(button.dataset.mode === s.mode));
  const target = picked();
  const sel = $('sel');
  sel.hidden = !target;
  if (target) {
    const percent = (value, of) => `${(value / of) * 100}%`;
    Object.assign(sel.style, { left: percent(target.x, frozen.width), top: percent(target.y, frozen.height), width: percent(target.w, frozen.width), height: percent(target.h, frozen.height) });
    sel.toggleAttribute('data-inside', (target.y / frozen.height) * innerHeight < 34);
    $('sel-size').textContent = `${target.w} × ${target.h}`;
  }
  $('pick-label').textContent = pickError ?? (s.mode === 'window' && !windows ? t('common.loading') : t(PICK_LABELS[s.mode]));
  $('pick-capture').disabled = !target || committing;
}

function setMode(mode) {
  if (committing || !MODES.includes(mode)) return;
  s.mode = mode;
  save();
  hover = pickError = null;
  if (mode === 'window' && frozen && !windows) loadWindows();
  drawPick();
  drawLaunch();
}

const pointAt = (event) => {
  const box = pickView.getBoundingClientRect();
  const [cx, cy] = [event.clientX - box.left, event.clientY - box.top];
  return { x: (cx / box.width) * frozen.width, y: (cy / box.height) * frozen.height, cx, cy };
};
const windowUnder = (point) => windowAt(windows ?? [], frozen.x + point.x, frozen.y + point.y);

// The crosshair and the loupe: the 11 × 11 pixels under the pointer, its position and its colour.
function guides(point) {
  for (const id of ['cross-x', 'cross-y', 'loupe']) $(id).hidden = false;
  $('cross-x').style.top = `${point.cy}px`;
  $('cross-y').style.left = `${point.cx}px`;
  const lens = $('loupe-view');
  const size = Math.round(116 * devicePixelRatio);
  if (lens.width !== size) lens.width = lens.height = size;
  const [x, y] = [Math.min(Math.floor(point.x), frozen.width - 1), Math.min(Math.floor(point.y), frozen.height - 1)];
  const loupe = lens.getContext('2d');
  loupe.imageSmoothingEnabled = false;
  loupe.clearRect(0, 0, size, size);
  loupe.drawImage(frozen.image, x - 5, y - 5, 11, 11, 0, 0, size, size);
  const cell = size / 11;
  loupe.fillStyle = frozen.cross;
  loupe.fillRect(5 * cell, 0, cell, size);
  loupe.fillRect(0, 5 * cell, size, cell);
  const [r, g, b] = frozen.pixels.getImageData(x, y, 1, 1).data;
  $('coords').textContent = `${x}, ${y} · ${hex(r, g, b)}`;
  const at = beside(point.cx, point.cy, innerWidth, innerHeight);
  Object.assign($('loupe').style, { left: `${at.left}px`, top: `${at.top}px` });
}

pickView.onpointerdown = (event) => {
  if (event.button !== 0 || !frozen || committing || event.target.closest('#deskbar')) return;
  const point = pointAt(event);
  pickError = null;
  if (s.mode !== 'region') {
    if (s.mode === 'window') hover = windowUnder(point);
    return commit();
  }
  event.preventDefault();
  drag = point;
  region = null;
  pickView.setPointerCapture(event.pointerId);
  drawPick();
};
pickView.onpointermove = (event) => {
  if (!frozen) return;
  const point = pointAt(event);
  if (s.mode === 'window') {
    const under = windowUnder(point);
    if (under !== hover) {
      hover = under;
      drawPick();
    }
  } else if (s.mode === 'region') {
    guides(point);
    if (!drag) return;
    region = selection(drag, point, frozen.width, frozen.height);
    drawPick();
  }
};
pickView.onpointerup = pickView.onpointercancel = () => {
  if (!drag) return;
  drag = null;
  if (region && (region.w < MIN_REGION || region.h < MIN_REGION)) region = null;
  drawPick();
};

// The toolbar moves by its grip, inside the screen.
$('grip').onpointerdown = (event) => {
  const grip = event.currentTarget;
  const bar = $('deskbar');
  const box = bar.getBoundingClientRect();
  const [dx, dy] = [event.clientX - box.left, event.clientY - box.top];
  grip.setPointerCapture(event.pointerId);
  grip.onpointermove = (move) => Object.assign(bar.style, {
    left: `${Math.min(Math.max(move.clientX - dx, 0), innerWidth - box.width)}px`,
    top: `${Math.min(Math.max(move.clientY - dy, 0), innerHeight - box.height)}px`,
    translate: 'none',
  });
  grip.onpointerup = grip.onpointercancel = () => {
    grip.onpointermove = grip.onpointerup = grip.onpointercancel = null;
  };
};
$('deskbar').addEventListener('click', (event) => {
  const button = event.target.closest('button[data-mode]');
  if (button) setMode(button.dataset.mode);
});
$('pick-capture').onclick = () => commit();
$('pick-cancel').onclick = () => cancelPick();

// Takes what is picked: a region or the whole screen from the frozen image, a window by capturing it on its own.
async function commit() {
  const target = frozen && !committing ? picked() : null;
  if (!target) return;
  const kind = s.mode;
  committing = true;
  drawPick();
  let shot;
  if (kind === 'window') {
    const result = await invoke('snap_capture', { options: { kind: 'window', hwnd: hover.hwnd, cursor: s.cursor } });
    shot = result.error ? null : await decode(result.png);
    if (!shot) {
      committing = false;
      pickError = result.error ? t('snap.capture.failed', { error: result.error }) : t('snap.image-failed');
      return drawPick();
    }
  } else if (kind === 'screen') shot = frozen;
  else shot = { image: await createImageBitmap(frozen.image, target.x, target.y, target.w, target.h) };
  leavePick(kind === 'screen');
  committing = false;
  openEditor(shot.image, kind, shot);
}

function cancelPick() {
  if (!frozen || committing) return;
  leavePick();
  if (back === 'edit' && picture) place('edit');
  else if (back === 'launch') place('launch');
  else close();
}

// ---------- Editor ----------
// A new picture on the canvas; png ({blob, base64}) is its file when the capture already is one.
function showPicture(image, kind, png) {
  if (picture?.image !== image) picture?.image.close();
  picture = { image, kind, at: Date.now(), rev: 0, blob: png.blob ?? null, base64: png.base64 ?? null, encoding: null, saved: null, written: false };
  canvas.width = image.width;
  canvas.height = image.height;
  canvas.getContext('2d').drawImage(image, 0, 0);
  closeText();
  $('toast').hidden = true;
  canvas.dispatchEvent(new CustomEvent('snap-image', { detail: { image, width: image.width, height: image.height, kind } }));
  encoded().then(drawFooter, () => {});
}

async function openEditor(image, kind, png) {
  showPicture(image, kind, png);
  await place('edit');
  drawLive();
  if (s.after !== 'editor') runAct(s.after);
}

// The picture as PNG, from what the canvas shows; encoded again only after 'snap-edited'.
function encoded() {
  const current = picture;
  if (current.encoding) return current.encoding;
  const job = (async () => {
    const blob = current.blob ?? await new Promise((resolve) => canvas.toBlob(resolve, 'image/png'));
    if (!blob) throw new Error(t('snap.image-failed'));
    return { blob, base64: current.base64 ?? await base64Of(blob) };
  })();
  current.encoding = job;
  // An edit while encoding drops this one: it must not come back as the picture.
  job.then((png) => {
    if (current.encoding === job) Object.assign(current, png);
  }, () => {
    if (current.encoding === job) current.encoding = null;
  });
  return job;
}
canvas.addEventListener('snap-edited', () => {
  if (!picture) return;
  Object.assign(picture, { rev: picture.rev + 1, blob: null, base64: null, encoding: null, written: false });
  drawLive();
  drawFooter();
  // The footer's file size, once the edits pause.
  clearTimeout(sizeTimer);
  sizeTimer = setTimeout(() => picture && encoded().then(drawFooter, () => {}), 600);
});

function drawLive() {
  if (!picture || view !== 'edit') return;
  const { width, height } = canvas;
  const percent = Math.round(((canvas.getBoundingClientRect().width * devicePixelRatio) / width) * 100);
  $('live').textContent = [t(MODE_NAMES[picture.kind]), `${width}×${height}`, t('snap.fit', { percent })].join(' · ');
}
new ResizeObserver(drawLive).observe($('shot'));

function drawFooter() {
  const ocr = editor.classList.contains('ocr');
  const state = ocr ? editor.dataset.state : 'result';
  $('status').dataset.s = state;
  $('status-text').textContent = t(STATES[state]);
  let line = '';
  if (ocr) line = state === 'result' ? tp('snap.ocr.lines', lines) : '';
  else if (picture) {
    const { width, height } = canvas;
    const language = currentLanguage();
    line = [`${width}×${height}`, 'PNG', picture.blob && bytesText(picture.blob.size, language), ago(Date.now() - picture.at, language, t('snap.just-now'))].filter(Boolean).join(' · ');
  }
  $('summary').textContent = note ?? line;
}
setInterval(() => {
  if (view === 'edit') drawFooter();
}, 30000);

function flash(text) {
  note = text;
  drawFooter();
  clearTimeout(noteTimer);
  noteTimer = setTimeout(() => {
    note = null;
    drawFooter();
  }, 5000);
}

// An icon from the page's sprite, as the markup writes them.
function symbol(id) {
  const svg = document.createElementNS(SVG, 'svg');
  const use = document.createElementNS(SVG, 'use');
  svg.setAttribute('class', 'icon icon--sm');
  svg.setAttribute('aria-hidden', 'true');
  use.setAttribute('href', `#${id}`);
  svg.append(use);
  return svg;
}

// The result of an action, over the editor: a check or an alert, the text, and maybe a button.
function toast(text, { bad = false, act = null } = {}) {
  const bar = $('toast');
  bar.toggleAttribute('data-bad', bad);
  bar.setAttribute('role', bad ? 'alert' : 'status');
  $('toast-icon').setAttribute('href', bad ? '#s-alert' : '#s-check');
  $('toast-text').textContent = text;
  const button = $('toast-act');
  button.hidden = !act;
  if (act) {
    const [label, run, icon] = act;
    button.replaceChildren(...(icon ? [symbol(icon), label] : [label]));
    button.onclick = () => {
      bar.hidden = true;
      run();
    };
  }
  bar.hidden = false;
  hideToastLater();
}
// It goes away on its own, later for longer text and a button, and never while the pointer or focus is on it.
function hideToastLater() {
  clearTimeout(toastTimer);
  const ms = Math.max(5000, $('toast-text').textContent.length * 60) + ($('toast-act').hidden ? 0 : 5000);
  toastTimer = setTimeout(() => {
    if ($('toast').matches(':hover, :focus-within')) hideToastLater();
    else $('toast').hidden = true;
  }, ms);
}

async function copyImage() {
  try {
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': encoded().then(({ blob }) => blob) })]);
    toast(t('snap.copied'));
  } catch (error) {
    toast(t('snap.copy.failed', { error: errorText(error) }), { bad: true });
  }
}

// Writes the picture to the Snap folder once, and over the same file after it changes. Answers {path, folder} or {error}.
async function writeFile() {
  const current = picture;
  if (current.written) return current.saved;
  const { rev } = current;
  let result;
  try {
    const { base64 } = await encoded();
    result = await invoke('snap_save', { png: base64, path: current.saved?.path });
  } catch (error) {
    result = { error: errorText(error) };
  }
  if (result.error) return result;
  Object.assign(current, { saved: { path: result.path, folder: result.folder }, written: current.rev === rev });
  return current.saved;
}

function saveFailed(error) {
  toast(t('snap.save.failed', { error }), { bad: true, act: [t('snap.folder.choose'), () => chooseFolder().then((changed) => changed && runAct('save'))] });
}

async function saveImage() {
  const saved = await writeFile();
  if (saved.error) return saveFailed(saved.error);
  toast(t('snap.saved', { folder: short(saved.folder) }), { act: [t('rec.clip.reveal'), () => reveal(saved.path), 'r-folder'] });
}

async function reveal(path) {
  const result = await invoke('snap_reveal', { path });
  if (result?.error) toast(t('rec.reveal.failed', { error: result.error }), { bad: true });
}

// Send to chat goes through the main window, the way Deck Rec's does: it knows the open chat, and answers 'snap-sent'.
function toMain(details) {
  return new Promise((resolve) => {
    const finish = (result) => {
      clearTimeout(timer);
      if (answer === finish) answer = null;
      resolve(result);
    };
    const timer = setTimeout(() => finish({ error: t('snap.send.failed') }), 5000);
    answer = finish;
    tauri.event.emitTo('main', 'snap-send', details).catch(() => finish({ error: t('snap.send.failed') }));
  });
}

async function sendImage() {
  const saved = await writeFile();
  if (saved.error) return saveFailed(saved.error);
  const result = await toMain({ path: saved.path });
  if (result.error) return toast(result.error, { bad: true, act: [t('snap.copy-instead'), () => runAct('copy')] });
  toast(t('snap.sent', { folder: result.folder }));
}

// ---------- Extract text ----------
async function readText() {
  const current = picture;
  editor.classList.add('ocr');
  annotations.sync();
  textState('loading');
  let result;
  try {
    const { base64 } = await encoded();
    result = await invoke('snap_ocr', { png: base64 });
  } catch (error) {
    result = { error: errorText(error) };
  }
  if (picture !== current || !editor.classList.contains('ocr')) return;
  if (result.error) {
    $('ocr-error').textContent = result.error;
    return textState('error');
  }
  $('ocr-text').value = result.text;
  $('ocr-boxes').replaceChildren(...result.lines.map((line) => {
    const box = document.createElementNS(SVG, 'rect');
    for (const [name, value] of Object.entries({ class: 'ocr-box', x: line.x, y: line.y, width: line.w, height: line.h, rx: 3 })) box.setAttribute(name, value);
    return box;
  }));
  lines = result.lines.length;
  textState(result.text.trim() ? 'result' : 'empty');
}

function textState(state) {
  editor.dataset.state = state;
  for (const node of $$('.rx-side [data-s]', editor)) node.hidden = node.dataset.s !== state;
  $('ocr-copy').disabled = $('ocr-send').disabled = state !== 'result';
  note = null;
  drawFooter();
}

function closeText() {
  editor.classList.remove('ocr');
  delete editor.dataset.state;
  $('ocr-boxes').replaceChildren();
  annotations.sync();
  note = null;
  drawFooter();
}

$('ocr-close').onclick = closeText;
$('ocr-retry').onclick = () => readText();
$('ocr-copy').onclick = async () => {
  try {
    await navigator.clipboard.writeText($('ocr-text').value);
    flash(t('snap.ocr.copied'));
  } catch (error) {
    toast(t('snap.copy.failed', { error: errorText(error) }), { bad: true });
  }
};
$('ocr-send').onclick = async () => {
  const text = $('ocr-text').value;
  if (!text.trim()) return;
  const button = $('ocr-send');
  button.disabled = true;
  const result = await toMain({ text });
  button.disabled = false;
  if (result.error) toast(result.error, { bad: true });
  else flash(t('snap.ocr.sent', { folder: result.folder }));
};

// ---------- Actions and keys ----------
const ACTS = { ocr: readText, copy: copyImage, save: saveImage, send: sendImage };
async function runAct(name) {
  const button = $('acts').querySelector(`[data-act="${name}"]`);
  if (!picture || !button || button.disabled) return;
  annotations.finish();
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  try {
    await ACTS[name]();
  } finally {
    button.disabled = false;
    button.removeAttribute('aria-busy');
  }
}
$('acts').onclick = (event) => {
  const button = event.target.closest('[data-act]');
  if (button) runAct(button.dataset.act);
};

document.addEventListener('click', (event) => {
  const action = event.target.closest('[data-do]')?.dataset.do;
  if (action === 'minimize') windowAction('minimize');
  else if (action === 'close') close();
  else if (action === 'new') startCapture();
});

document.addEventListener('keydown', (event) => {
  if (event.defaultPrevented || document.querySelector('select:open') || $('snap-settings').matches(':popover-open')) return;
  const { key } = event;
  if (view === 'pick') {
    if (key === 'Escape') cancelPick();
    // On a focused button, Enter presses that button.
    else if (key === 'Enter' && !event.target.closest('button')) commit();
    else if (!event.ctrlKey && !event.altKey && !event.metaKey) setMode({ r: 'region', w: 'window', f: 'screen' }[key.toLowerCase()]);
    return;
  }
  if (view === 'edit' && annotations.key(event)) return;
  if (key === 'Escape') {
    if (editor.classList.contains('ocr') && view === 'edit') closeText();
    else close();
    return;
  }
  if (view !== 'edit' || editor.classList.contains('ocr') || !event.ctrlKey || event.altKey || event.shiftKey || event.metaKey) return;
  const act = { e: 'ocr', s: 'save', c: 'copy', enter: 'send' }[key.toLowerCase()];
  // Ctrl+C copies selected text as usual.
  if (!act || (act === 'copy' && (event.target.matches('input, textarea') || getSelection().toString()))) return;
  event.preventDefault();
  runAct(act);
});

// A new layout resizes the editor's window.
const annotations = initEditor({ onLayout: () => view === 'edit' && place('edit') });
shown = !startAsked && document.hasFocus();
ready = true;
setView('launch');
drawLaunch();
loadMonitors();
loadFolder();
if (startAsked) startCapture();
