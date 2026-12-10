// Deck Rec: its own window (rec.html), opened by the main window's record button. Every option persists in localStorage
// 'deckRec' (shared with the main window) and maps to recorder_start; the preview, meters and recordings are live.
import { loadLocale, applyI18n, t, tp, currentLanguage } from './i18n.mjs';
import { infoIcons, initTooltips } from './tips.mjs';
import { barRect, camRect, cameraInputs, cardRect, fitFramePlacement, frameRect, FULL_FRAME, imageFrame, openCamera, paintFrameImage, saveFrameImage, spaceText } from './rec-live.mjs';

const tauri = window.__TAURI__;
// Commands answer {error} when they fail; a rejected call (a missing command, a refused permission) takes the same shape.
const invoke = (command, args) => tauri.core.invoke(command, args).catch((error) => ({ error: String(error) }));
const $ = (id) => document.getElementById(id);
const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
const root = $('rec');

await loadLocale();
applyI18n();
infoIcons();
for (const label of $$('[data-sec]')) label.lastChild.textContent = t('rec.seconds', { count: Number(label.dataset.sec) });
document.title = t('settings.recorder.title');
initTooltips($('tooltip'));
// The language is the main window's setting, which reloads it when it changes; Deck Rec follows.
addEventListener('storage', (event) => {
  if (event.key === 'language') location.reload();
});

// recorder_start's options under the names the old record dialog saved in 'recorderOptions', then what only Deck Rec uses.
const DEFAULTS = {
  kind: 'monitor', monitor: 0, hwnd: null, rect: null,
  mic: true, micDevice: null, micGain: 1, system: true, app: null, systemGain: 1,
  fps: 60, height: 1080, clicks: true, zoom: false, game: false, cursor: true, noise: false, gate: false, tracks: false,
  mode: 'full', pin: false, ratio: 'free', transcribe: true, engine: null, language: 'auto', sendTo: 'ask', countdown: 3,
  frame: { style: 'corners', color: 'rec', image: null, tag: true, placements: {} },
  bar: { show: true, inVideo: false, shrink: true, drawOverCamera: true },
  camera: { on: false, device: null, shape: 'circle', size: 'm', pos: 'br' },
};
function stored(key) {
  try {
    return JSON.parse(localStorage.getItem(key));
  } catch {
    return null;
  }
}
const saved = stored('deckRec') ?? stored('recorderOptions') ?? {};
export const settings = { ...DEFAULTS, ...saved };
// Settings without 'gate' predate working separate tracks, when 'tracks' was on by default and did nothing.
if (!Object.hasOwn(saved, 'gate')) settings.tracks = false;
for (const group of ['frame', 'bar', 'camera']) settings[group] = { ...DEFAULTS[group], ...saved[group] };
const s = settings;
if (!['monitor', 'window', 'region', 'camera'].includes(s.kind)) s.kind = 'monitor';
const save = () => localStorage.setItem('deckRec', JSON.stringify(s));
// Saved at once, so the main window reads the same options before anything changes.
save();

const RATIOS = { '16:9': 16 / 9, '9:16': 9 / 16, '1:1': 1 };
const COLORS = { rec: 'var(--color-rec)', accent: 'var(--color-accent)', cool: 'var(--color-cool)', ink: 'var(--color-ink)' };
// From 'recorder-state': the recorded time (pauses left out) when it came, and when it came.
let rec = { state: 'stopped', ms: 0, at: 0, id: null };
const recording = () => rec.state !== 'stopped';
let busy = false;
// A line in the footer until the next change: {text, error}.
let message = null;
let messageTimer = 0;
let sources = null;
let cameras = [];
let shotSize = null;
let folder = null;
let spaceRequest;
let lib = null;
let camShown = false;

function node(tag, className, text) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (text !== undefined) element.textContent = text;
  return element;
}

// The `.empty` pattern for loading, empty and error; an error passes retry to get a Retry button.
function emptyState(text, retry, retryLabel = t('common.retry')) {
  const box = node('div', 'empty');
  box.append(node('p', '', text));
  if (retry) {
    const button = node('button', 'btn', retryLabel);
    button.type = 'button';
    button.onclick = retry;
    box.append(button);
  }
  return box;
}

const decimal = new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 });
const sizeText = (bytes) => (bytes >= 1e9 ? t('voice.size-gb', { size: decimal.format(bytes / 1e9) }) : t('voice.size-mb', { size: decimal.format(bytes / 1e6) }));
const two = (n) => String(n).padStart(2, '0');
const clipTime = (ms) => `${two(Math.floor(ms / 60000))}:${two(Math.floor(ms / 1000) % 60)}`;
const timecode = (ms) => `${two(Math.floor(ms / 3600000))}:${two(Math.floor(ms / 60000) % 60)}:${two(Math.floor(ms / 1000) % 60)}`;
const dims = (width, height) => (width && height ? `${width}×${height}` : '');
const check = (name, value) => {
  for (const input of $$(`input[name="${name}"]`)) input.checked = input.value === String(value);
};
const press = (selector, on) => {
  for (const button of $$(selector)) button.setAttribute('aria-pressed', String(Boolean(on(button))));
};
const pick = (select, value) => {
  select.value = value == null ? '' : String(value);
  if (select.selectedIndex < 0) select.selectedIndex = 0;
};
const windowAction = (action) => invoke('window_action', { action });

function fail(text) {
  message = { text, error: true };
  drawFooter();
}
function note(text) {
  message = { text, error: false };
  drawFooter();
  clearTimeout(messageTimer);
  messageTimer = setTimeout(() => {
    if (message?.text !== text) return;
    message = null;
    drawFooter();
  }, 5000);
}

// Whether the chosen source can be recorded now.
function ready() {
  if (!sources) return false;
  if (s.kind === 'window') return sources.windows.some((window) => window.hwnd === s.hwnd);
  if (s.kind === 'camera') return cameras.length > 0;
  return Boolean(sources.monitors[s.monitor]) && (s.kind !== 'region' || Boolean(s.rect));
}

function source() {
  const screenVideo = $('pv-desk').querySelector('video');
  if (s.kind === 'window') return { name: sources?.windows.find((window) => window.hwnd === s.hwnd)?.title ?? t('recorder.source.window'), size: shotSize && dims(shotSize.width, shotSize.height) };
  if (s.kind === 'region') return { name: t('recorder.source.area'), size: s.rect && dims(s.rect.width, s.rect.height) };
  if (s.kind === 'camera') return { name: t('rec.camera'), size: screenVideo && dims(screenVideo.videoWidth, screenVideo.videoHeight) };
  const monitor = sources?.monitors[s.monitor];
  return { name: t('rec.screen.name', { n: s.monitor + 1 }), size: monitor && dims(monitor.width, monitor.height) };
}

function draw() {
  root.dataset.mode = s.mode;
  check('mode', s.mode);
  check('kind', s.kind);
  $('targets').dataset.kind = s.kind;
  const slide = document.querySelector('.slide');
  const labels = $$('label', slide).filter((label) => s.mode !== 'basic' || !label.hasAttribute('data-full'));
  slide.style.setProperty('--n', labels.length);
  slide.style.setProperty('--i', Math.max(0, labels.findIndex((label) => label.querySelector(':checked'))));
  press('#map button', (button) => Number(button.dataset.monitor) === s.monitor);
  const monitor = sources?.monitors[s.monitor];
  $('monitor-name').textContent = monitor ? t('rec.screen.name', { n: s.monitor + 1 }) : '';
  $('monitor-size').textContent = monitor ? dims(monitor.width, monitor.height) : '';
  pick($('window'), s.hwnd);
  $('ratio').value = s.ratio;
  $('area-size').textContent = s.rect ? dims(s.rect.width, s.rect.height) : t('recorder.area.none');
  $('area').disabled = !monitor;
  pick($('camera-source'), s.camera.device);
  pick($('camera-device'), s.camera.device);
  press('.qt', (button) => s[button.dataset.q]);
  for (const channel of $$('.ch')) {
    const muted = !s[channel.dataset.ch];
    channel.toggleAttribute('data-muted', muted);
    const mute = channel.querySelector('.ch__mute');
    mute.setAttribute('aria-pressed', String(muted));
    mute.dataset.tip = t(muted ? 'rec.unmute' : 'rec.mute');
  }
  pick($('app'), s.app);
  pick($('mic-device'), s.micDevice);
  for (const [id, gain] of [['system-gain', s.systemGain], ['mic-gain', s.micGain]]) {
    $(id).value = Math.round(gain * 100);
    $(id).closest('.ch__fader').querySelector('output').textContent = t('common.percent', { percent: $(id).value });
  }
  $('noise').checked = s.noise;
  $('gate').checked = s.gate;
  $('tracks').checked = s.tracks;
  $('cam-on').checked = s.camera.on;
  check('shape', s.camera.shape);
  check('size', s.camera.size);
  press('.corners button', (button) => button.dataset.pos === s.camera.pos);
  press('.fr', (button) => button.dataset.f === s.frame.style);
  const image = document.querySelector('.fr[data-f="image"]');
  image.dataset.tip = [t('rec.frame.image.tip'), s.frame.image].filter(Boolean).join('\n');
  press('.sw', (button) => button.dataset.color === s.frame.color);
  $('frame-tag').checked = s.frame.tag;
  $('bar-show').checked = s.bar.show;
  $('bar-video').checked = s.bar.inVideo;
  $('bar-shrink').checked = s.bar.shrink;
  $('bar-draw-camera').checked = s.bar.drawOverCamera;
  check('cd', s.countdown);
  pick($('quality'), s.height);
  // Game mode records at 60 fps without clicks or zoom; their own choices come back when it is off.
  check('fps', s.game ? 60 : s.fps);
  $('clicks').checked = s.clicks && !s.game;
  $('zoom').checked = s.zoom && !s.game;
  for (const input of [...$$('input[name="fps"]'), $('clicks'), $('zoom')]) input.disabled = s.game;
  $('cursor').checked = s.cursor;
  $('game').checked = s.game;
  $('transcribe').checked = s.transcribe;
  $('language').value = s.language;
  $('engine').value = engineOf();
  $('engine').disabled = !s.transcribe;
  $('engine').querySelector('[value="local"]').textContent = t(localReady === false ? 'rec.engine.local-missing' : 'rec.engine.local');
  $('send-to').value = s.sendTo;
  $('rec-pin').setAttribute('aria-pressed', String(s.pin));
  drawPreview();
  drawFooter();
}

function drawPreview() {
  $('pv-frame').dataset.f = s.frame.style;
  drawFramePlacement();
  document.documentElement.style.setProperty('--frame-color', COLORS[s.frame.color] ?? COLORS.rec);
  const cam = $('pv-cam');
  cam.hidden = !s.camera.on || s.kind === 'camera' || recording();
  Object.assign(cam.dataset, { shape: s.camera.shape, size: s.camera.size, pos: s.camera.pos });
  if (s.kind === 'window' && sources && !s.hwnd) $('pv-desk').replaceChildren(emptyState(t('recorder.window.empty')));
  const { name, size } = source();
  $('pv-live').textContent = [t('rec.preview'), name, size].filter(Boolean).join(' · ');
}

function drawFooter() {
  const state = message?.error ? 'error' : rec.state === 'stopped' ? 'ready' : rec.state;
  $('status').dataset.state = state;
  $('status-text').textContent = message?.text ?? t({ ready: 'rec.ready', recording: 'rec.recording', paused: 'rec.paused' }[state]);
  const { name, size } = source();
  $('summary').textContent = [`${size || name} → ${s.height ? `${s.height}p` : t('rec.quality.original')}`, t('recorder.fps.value', { fps: s.game ? 60 : s.fps }), 'MP4'].join(' · ');
  refreshSpace();
  const button = $('recbtn');
  const on = recording();
  button.toggleAttribute('data-recording', on);
  button.lastChild.textContent = t(on ? 'rec.stop' : 'rec.record');
  button.dataset.tip = t(on ? 'recorder.stop.tip' : 'recorder.start');
  button.disabled = busy || (!on && !ready());
  drawTime();
}

const elapsed = () => (rec.state === 'stopped' ? 0 : rec.ms + (rec.state === 'recording' ? performance.now() - rec.at : 0));
const drawTime = () => {
  $('tc').textContent = timecode(elapsed());
};
setInterval(() => {
  if (rec.state === 'recording') drawTime();
}, 1000);

function changed() {
  message = null;
  save();
  draw();
  syncLive();
  if (session.phase !== 'idle') publish();
}

// A new source: the preview waits for its first picture.
function resetDesk() {
  shotSize = null;
  $('pv-screen').style.setProperty('--ar', '16 / 9');
  $('pv-desk').replaceChildren(emptyState(t('common.loading')));
}

// The speech engine: the one picked here, else the one chosen for dictation in Settings (Anthropic voice, or the local model).
const engineOf = () => s.engine ?? (localStorage.getItem('voiceMode') === 'anthropic' ? 'anthropic' : 'local');
const voiceModel = () => localStorage.getItem('voiceModel') ?? 'medium';
// Whether the local voice model is downloaded; null until asked.
let localReady = null;
async function checkLocal() {
  const voice = await invoke('voice_status', { model: voiceModel() });
  localReady = !voice.error && voice.needs === 0;
  draw();
}

// What each control sets, as a path into the settings.
const FIELDS = {
  window: 'hwnd', ratio: 'ratio', 'camera-source': 'camera.device', 'camera-device': 'camera.device', app: 'app', 'mic-device': 'micDevice',
  'system-gain': 'systemGain', 'mic-gain': 'micGain', noise: 'noise', gate: 'gate', tracks: 'tracks', 'cam-on': 'camera.on', 'frame-tag': 'frame.tag',
  'bar-show': 'bar.show', 'bar-video': 'bar.inVideo', 'bar-shrink': 'bar.shrink', 'bar-draw-camera': 'bar.drawOverCamera', quality: 'height', cursor: 'cursor', clicks: 'clicks',
  zoom: 'zoom', game: 'game', transcribe: 'transcribe', engine: 'engine', language: 'language', 'send-to': 'sendTo',
  mode: 'mode', kind: 'kind', shape: 'camera.shape', size: 'camera.size', cd: 'countdown', fps: 'fps',
};
const NUMBERS = new Set(['hwnd', 'app', 'height', 'countdown', 'fps']);
function setField(input) {
  const path = FIELDS[input.id || input.name];
  if (!path) return null;
  const value = input.type === 'checkbox' ? input.checked
    : input.type === 'range' ? Number(input.value) / 100
    : input.value === '' ? null
    : NUMBERS.has(path) ? Number(input.value) : input.value;
  const keys = path.split('.');
  const last = keys.pop();
  keys.reduce((object, key) => object[key], s)[last] = value;
  return path;
}

document.addEventListener('input', (event) => {
  if (event.target.type !== 'range' || !setField(event.target)) return;
  event.target.closest('.ch__fader').querySelector('output').textContent = t('common.percent', { percent: event.target.value });
});
document.addEventListener('change', (event) => {
  const input = event.target;
  if (input.name === 'tab') return setTab(input.value);
  const path = setField(input);
  if (!path) return;
  if (path === 'kind' || path === 'hwnd') resetDesk();
  if (path === 'ratio') fitArea();
  // The running bar's window leaves or joins the video at once, shown or hidden as it is.
  if (path === 'bar.inVideo' && live()) invoke('rec_window', { label: 'rec-bar', show: s.bar.show || session.noteOpen, exclude: !s.bar.inVideo });
  if (path === 'bar.drawOverCamera' && live()) {
    raiseOverlays().then(({ error }) => { if (error) fail(error); });
  }
  // Basic has no camera source.
  if (path === 'mode' && s.mode === 'basic' && s.kind === 'camera') {
    s.kind = 'monitor';
    resetDesk();
  }
  changed();
});

document.addEventListener('click', (event) => {
  const button = event.target.closest('button');
  if (!button) return;
  if (button.closest('#map')) {
    s.monitor = Number(button.dataset.monitor);
    // An area belongs to its screen.
    s.rect = null;
    resetDesk();
  } else if (button.matches('.qt')) s[button.dataset.q] = !s[button.dataset.q];
  else if (button.matches('.ch__mute')) s[button.closest('.ch').dataset.ch] = !s[button.closest('.ch').dataset.ch];
  else if (button.closest('.corners')) s.camera.pos = button.dataset.pos;
  else if (button.matches('.sw')) s.frame.color = button.dataset.color;
  else if (button.matches('.fr')) return pickFrame(button.dataset.f);
  else if (button.matches('.rail__tab')) return showPane(button.dataset.p);
  else if (button.matches('.mdl__close')) {
    // The close button in a dialog's head acts as Escape.
    const dialog = button.closest('dialog');
    if (dialog?.open && dialog.dispatchEvent(new Event('cancel', { cancelable: true }))) dialog.close();
    return;
  } else return;
  changed();
});

function showPane(name) {
  for (const tab of $$('.rail__tab')) tab.setAttribute('aria-selected', String(tab.dataset.p === name));
  for (const pane of $$('.pane')) pane.hidden = pane.dataset.p !== name;
  drawFramePlacement();
}

function pickFrame(style) {
  // The first custom image is selected once its file is read.
  if (style === 'image' && !s.frame.image) return $('frame-file').click();
  frameError();
  s.frame.style = style;
  changed();
}
const FRAME_IMAGE_MAX = 20 * 1024 * 1024;
const FRAME_IMAGE_MIN = 64;
const FRAME_IMAGE_TYPES = /\.(png|jpe?g|webp|gif|svg)$/i;
// Why the chosen image cannot frame the target, under the tiles until the next pick.
function frameError(text = '') {
  $('frame-error').textContent = text;
  $('frame-error').hidden = !text;
}
const readDataUrl = (file) => new Promise((resolve, reject) => {
  const reader = new FileReader();
  reader.onload = () => resolve(reader.result);
  reader.onerror = () => reject(reader.error);
  reader.readAsDataURL(file);
});
$('frame-file').onchange = async () => {
  const [file] = $('frame-file').files;
  // Choosing the same file again is a change too.
  $('frame-file').value = '';
  if (!file) return;
  frameError();
  if (!FRAME_IMAGE_TYPES.test(file.name)) return frameError(t('rec.frame.image.type'));
  if (file.size > FRAME_IMAGE_MAX) return frameError(t('rec.frame.image.too-big'));
  let aspect;
  try {
    const url = await readDataUrl(file);
    const image = new Image();
    image.src = url;
    await image.decode();
    // An SVG scales to any size.
    if (!/\.svg$/i.test(file.name) && Math.min(image.naturalWidth, image.naturalHeight) < FRAME_IMAGE_MIN) return frameError(t('rec.frame.image.too-small'));
    aspect = image.naturalHeight ? image.naturalWidth / image.naturalHeight : null;
    await saveFrameImage(url);
  } catch (error) {
    return frameError(t('rec.frame.image.failed', { error: error?.message || String(error) }));
  }
  // imageAt tells the frame windows to read the image again when the name stays the same.
  Object.assign(s.frame, { style: 'image', image: file.name, imageAt: Date.now(), imageAspect: aspect });
  changed();
};

const framePreview = $('pv-frame-image');
const frameHandles = $('frame-handles');
const frameScreen = $('pv-screen');
const placement = () => s.frame.placements?.[s.frame.style] ?? FULL_FRAME;

function drawFramePlacement() {
  const { width: w, height: h } = frameScreen.getBoundingClientRect();
  paintFrameImage(framePreview, s.frame, { x: 0, y: 0, w, h });
  $('frame-placement').hidden = !imageFrame(s.frame.style);
  $('frame-choose-row').hidden = s.frame.style !== 'image';
  frameHandles.hidden = framePreview.hidden || s.mode === 'basic' || document.querySelector('.pane[data-p="frame"]').hidden;
  $('frame-opacity').value = Math.round(placement().opacity * 100);
  $('frame-opacity-value').textContent = t('common.percent', { percent: $('frame-opacity').value });
}
new ResizeObserver(drawFramePlacement).observe(frameScreen);

function putFramePlacement(next, commit = true) {
  const { width, height } = frameScreen.getBoundingClientRect();
  if (!width || !height) return;
  s.frame.placements ??= {};
  s.frame.placements[s.frame.style] = fitFramePlacement(next, width, height);
  drawFramePlacement();
  if (commit) saveFramePlacement();
}

function saveFramePlacement() {
  save();
  if (session.phase !== 'idle') publish(['rec-frame']);
}

for (const button of $$('[data-place]')) {
  button.onclick = () => {
    const place = button.dataset.place;
    const { opacity } = placement();
    if (place === 'fill') return putFramePlacement({ ...FULL_FRAME, opacity });
    const { width, height } = frameScreen.getBoundingClientRect();
    if (!width || !height) return;
    let aspect = width / height;
    if (s.frame.style === 'image') {
      const img = framePreview.querySelector('img');
      if (s.frame.imageAspect) aspect = s.frame.imageAspect;
      else if (img.naturalWidth && img.naturalHeight) aspect = img.naturalWidth / img.naturalHeight;
    }
    const center = place === 'center';
    const w = Math.min(center ? 0.4 : 0.25, 0.96 * height * aspect / width);
    const h = w * width / (height * aspect);
    putFramePlacement({
      ...FULL_FRAME, w, h, opacity,
      x: center ? 0.5 : place[1] === 'l' ? 0.02 + w / 2 : 0.98 - w / 2,
      y: center ? 0.5 : place[0] === 't' ? 0.02 + h / 2 : 0.98 - h / 2,
    });
  };
}
$('frame-choose').onclick = () => $('frame-file').click();
$('frame-reset').onclick = () => putFramePlacement(FULL_FRAME);
$('frame-opacity').oninput = (event) => {
  s.frame.placements ??= {};
  s.frame.placements[s.frame.style] = { ...placement(), opacity: Number(event.target.value) / 100 };
  drawFramePlacement();
};
$('frame-opacity').onchange = saveFramePlacement;

const TAU = 2 * Math.PI;
let frameDrag;
frameHandles.onpointerdown = (event) => {
  const button = event.target.closest('button[data-h]');
  if (!button || event.button !== 0 || frameDrag) return;
  const { left, top, width, height } = frameScreen.getBoundingClientRect();
  const p = fitFramePlacement(placement(), width, height);
  frameDrag = { handle: button.dataset.h, id: event.pointerId, p, width, height,
    x: event.clientX, y: event.clientY, cx: left + p.x * width, cy: top + p.y * height };
  frameHandles.setPointerCapture(event.pointerId);
  frameHandles.querySelector('.frame-move').focus({ preventScroll: true });
  event.preventDefault();
};

frameHandles.onpointermove = (event) => {
  if (frameDrag?.id !== event.pointerId) return;
  const { handle, p, width, height, x, y, cx, cy } = frameDrag;
  const dx = event.clientX - x, dy = event.clientY - y;
  if (handle === 'move') {
    putFramePlacement({ ...p, x: p.x + dx / width, y: p.y + dy / height }, false);
  } else if (handle === 'rotate') {
    const angle = Math.atan2(event.clientY - cy, event.clientX - cx) - Math.atan2(y - cy, x - cx);
    let rotation = p.rotation + angle / TAU;
    if (event.shiftKey) rotation = Math.round(rotation * 24) / 24;
    putFramePlacement({ ...p, rotation: ((rotation % 1) + 1) % 1 }, false);
  } else {
    const sx = handle[1] === 'l' ? -1 : 1, sy = handle[0] === 't' ? -1 : 1;
    const cos = Math.cos(p.rotation * TAU), sin = Math.sin(p.rotation * TAU);
    const w = p.w * width, h = p.h * height;
    const dw = sx * (dx * cos + dy * sin), dh = sy * (-dx * sin + dy * cos);
    const minW = Math.min(w, 16), minH = Math.min(h, 16);
    const scale = Math.max(minW / w, minH / h, 1 + (dw * w + dh * h) / (w * w + h * h));
    const nextW = event.shiftKey ? Math.max(minW, w + dw) : w * scale;
    const nextH = event.shiftKey ? Math.max(minH, h + dh) : h * scale;
    // About the opposite corner, in the image's rotated coordinate system.
    const localX = sx * (nextW - w) / 2, localY = sy * (nextH - h) / 2;
    putFramePlacement({ ...p, w: nextW / width, h: nextH / height,
      x: p.x + (localX * cos - localY * sin) / width, y: p.y + (localX * sin + localY * cos) / height }, false);
  }
};
frameHandles.onlostpointercapture = () => {
  frameDrag = null;
  saveFramePlacement();
};

frameHandles.onkeydown = (event) => {
  const delta = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[event.key];
  if (!delta) return;
  const { width, height } = frameScreen.getBoundingClientRect();
  const p = fitFramePlacement(placement(), width, height);
  const step = event.shiftKey ? 10 : 1;
  putFramePlacement({ ...p, x: p.x + delta[0] * step / width, y: p.y + delta[1] * step / height });
  event.preventDefault();
};

$('rec-pin').onclick = () => {
  s.pin = !s.pin;
  windowAction(s.pin ? 'pin' : 'unpin');
  changed();
};
$('rec-min').onclick = () => windowAction('minimize');
// Closing hides the window; a recording keeps going.
$('rec-close').onclick = () => windowAction('hide');
if (s.pin) windowAction('pin');
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && !event.defaultPrevented && !document.querySelector('dialog[open], select:open')) {
    // The countdown's frame takes no keys, so Esc here cancels it.
    if (cancelCountdown) cancelCountdown();
    else windowAction('hide');
  }
  else if (event.ctrlKey && event.shiftKey && !event.altKey && event.code === 'KeyR') {
    event.preventDefault();
    if (!event.repeat && !$('recbtn').disabled) $('recbtn').click();
  }
});

function setTab(tab, load = true) {
  root.dataset.tab = tab;
  check('tab', tab);
  if (load && tab === 'lib') loadLib();
  syncLive();
}
tauri.event.listen('rec-tab', ({ payload }) => setTab(payload?.tab === 'lib' ? 'lib' : 'rec'));

// Sources: screens for the map, windows, and the apps and microphones for the mixer.
async function loadSources() {
  if (!sources) $('pv-desk').replaceChildren(emptyState(t('common.loading')));
  const result = await invoke('recorder_sources');
  if (result.error) {
    sources = null;
    $('pv-desk').replaceChildren(emptyState(t('recorder.sources-failed', { error: result.error }), loadSources));
    return draw();
  }
  sources = result;
  const { monitors, windows, mics } = result;
  const select = $('window');
  select.replaceChildren(...(windows.length ? windows.map((window) => new Option(`${window.title} · ${window.process}`, window.hwnd)) : [new Option(t('recorder.window.empty'), '')]));
  select.disabled = !windows.length;
  const apps = new Map();
  for (const { pid, process, title } of windows) {
    if (Number.isInteger(pid) && pid > 0 && !apps.has(pid)) apps.set(pid, `${process} · ${title}`);
  }
  $('app').replaceChildren($('app').options[0], ...[...apps].map(([pid, name]) => new Option(name, pid)));
  $('mic-device').replaceChildren($('mic-device').options[0], ...mics.map((mic) => new Option(mic.name, mic.id)));
  if (!monitors[s.monitor]) Object.assign(s, { monitor: 0, rect: null });
  if (!windows.some((window) => window.hwnd === s.hwnd)) s.hwnd = windows[0]?.hwnd ?? null;
  if (s.app !== null && !apps.has(s.app)) s.app = null;
  if (s.micDevice && !mics.some((mic) => mic.id === s.micDevice)) s.micDevice = null;
  drawMap(monitors);
  draw();
  syncLive();
}

function drawMap(monitors) {
  $('map').replaceChildren(...monitors.map((monitor) => {
    const button = node('button', null, String(monitor.index + 1));
    button.type = 'button';
    button.dataset.monitor = monitor.index;
    button.setAttribute('aria-label', t('rec.screen.name', { n: monitor.index + 1 }));
    button.dataset.tip = t('rec.screen.tip', { n: monitor.index + 1, size: dims(monitor.width, monitor.height) });
    return button;
  }));
}

async function loadCameras() {
  cameras = await cameraInputs();
  for (const select of [$('camera-source'), $('camera-device')]) {
    const options = cameras.filter((device) => device.deviceId).map((camera, i) => new Option(camera.label || t('rec.camera.n', { n: i + 1 }), camera.deviceId));
    select.replaceChildren(new Option(t(cameras.length ? 'rec.camera.default' : 'rec.camera.none'), ''), ...options);
    select.disabled = !options.length;
  }
  draw();
  syncLive();
}
navigator.mediaDevices.addEventListener('devicechange', loadCameras);

// Live: the preview, the meters and the camera run while the window shows the Record tab.
const active = () => document.visibilityState === 'visible' && root.dataset.tab === 'rec';
function syncLive() {
  syncMeters();
  syncCamera();
  shootLoop();
}
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible') {
    loadSources();
    loadCameras();
    loadFolder();
    if (root.dataset.tab === 'lib') loadLib();
  }
  syncLive();
});

// A snapshot about every second; an area shows its part of the screen.
let shooting = false;
let wake = null;
const target = () => ({ monitor: s.monitor, hwnd: s.kind === 'window' ? s.hwnd : null });
async function shootLoop() {
  wake?.();
  if (shooting) return;
  shooting = true;
  while (active() && sources && s.kind !== 'camera' && !(s.kind === 'window' && !s.hwnd)) {
    const asked = target();
    const shot = await invoke('recorder_snapshot', asked);
    if (JSON.stringify(asked) !== JSON.stringify(target()) || s.kind === 'camera') continue;
    if (active()) await showShot(shot);
    await new Promise((resolve) => {
      wake = resolve;
      setTimeout(resolve, 1000);
    });
    wake = null;
  }
  shooting = false;
}

async function showShot(shot) {
  const desk = $('pv-desk');
  if (shot.error) return desk.replaceChildren(emptyState(t('rec.preview.failed', { error: shot.error }), shootLoop));
  const image = Object.assign(new Image(), { className: 'screen__shot', alt: '', src: `data:image/png;base64,${shot.png}` });
  try {
    await image.decode();
  } catch (error) {
    return desk.replaceChildren(emptyState(t('rec.preview.failed', { error: String(error) }), shootLoop));
  }
  if (s.kind === 'camera') return;
  const box = s.kind === 'region' && s.rect ? s.rect : { x: 0, y: 0, width: shot.width, height: shot.height };
  $('pv-screen').style.setProperty('--ar', `${box.width} / ${box.height}`);
  Object.assign(image.style, { width: `${(shot.width / box.width) * 100}%`, height: `${(shot.height / box.height) * 100}%`, left: `${(-box.x / box.width) * 100}%`, top: `${(-box.y / box.height) * 100}%` });
  shotSize = { width: shot.width, height: shot.height };
  desk.replaceChildren(image);
  drawPreview();
  drawFooter();
}

// The camera: the bubble over the preview, or the whole preview for the Camera source.
let camStream = null;
let camWanted = null;
let camRequest = 0;
const screenVideo = Object.assign(node('video', 'screen__shot'), { muted: true, playsInline: true, autoplay: true });
screenVideo.addEventListener('loadedmetadata', () => {
  $('pv-screen').style.setProperty('--ar', `${screenVideo.videoWidth} / ${screenVideo.videoHeight}`);
  drawPreview();
  drawFooter();
});
async function syncCamera() {
  const want = active() && !recording() && !camShown && (s.kind === 'camera' || s.camera.on) ? s.camera.device ?? '' : null;
  if (want !== camWanted) {
    camWanted = want;
    const request = ++camRequest;
    const current = () => request === camRequest;
    camStream?.getTracks().forEach((track) => track.stop());
    camStream = null;
    if (want !== null) {
      try {
        const stream = await openCamera(want, current, (id) => {
          s.camera.device = camWanted = id;
          save();
          draw();
        });
        if (!stream) return;
        if (!current()) return stream.getTracks().forEach((track) => track.stop());
        camStream = stream;
        // Device names come with the permission.
        if (!cameras.length || cameras.some((camera) => !camera.label)) loadCameras();
      } catch (error) {
        if (!current()) return;
        camWanted = null;
        if (s.kind === 'camera') $('pv-desk').replaceChildren(emptyState(t('rec.camera.failed', { error: String(error) }), syncCamera));
        else fail(t('rec.camera.failed', { error: String(error) }));
        return;
      }
    }
  }
  $('pv-cam-video').srcObject = s.kind === 'camera' ? null : camStream;
  screenVideo.srcObject = s.kind === 'camera' ? camStream : null;
  if (s.kind === 'camera' && camStream && screenVideo.parentElement !== $('pv-desk')) $('pv-desk').replaceChildren(screenVideo);
}

// Meters: a level monitor runs while the window shows the Record tab and nothing records; a recording sends its own levels.
let metering = 'null';
function syncMeters() {
  const options = active() && !recording() ? { mic: s.mic, micDevice: s.micDevice, micGain: s.micGain, system: s.system, app: s.app, systemGain: s.systemGain } : null;
  const key = JSON.stringify(options);
  if (key === metering) return;
  metering = key;
  if (!recording()) showLevels(null);
  invoke('recorder_monitor', { options }).then((result) => {
    if (result?.error && key === metering) fail(t('rec.meters.failed', { error: result.error }));
  });
}

// The mixer's scale puts -60, -40, -20, -10 and 0 dB evenly apart; the meters follow it.
const STOPS = [[-60, 0], [-40, 0.25], [-20, 0.5], [-10, 0.75], [0, 1]];
function meterPosition(level) {
  const db = 20 * Math.log10(Math.max(level, 1e-6));
  const upper = STOPS.findIndex(([stop]) => db <= stop);
  if (upper <= 0) return upper === 0 ? 0 : 1;
  const [[d0, p0], [d1, p1]] = [STOPS[upper - 1], STOPS[upper]];
  return p0 + ((p1 - p0) * (db - d0)) / (d1 - d0);
}
const lightUp = (bars, position) => bars.forEach((bar, i) => bar.classList.toggle('on', i < Math.round(position * bars.length)));
function showLevels(levels) {
  for (const channel of ['system', 'mic']) {
    const position = s[channel] ? meterPosition(levels?.[channel] ?? 0) : 0;
    const meter = document.querySelector(`.rx-meter[data-src="${channel}"]`);
    meter.toggleAttribute('data-off', !s[channel]);
    lightUp($$('.bars i', meter), position);
    lightUp($$(`.ch[data-ch="${channel}"] .vu i`), position);
    $$(`.lvl[data-src="${channel}"] i`).forEach((bar, i) => {
      bar.style.height = `${Math.max(20, position * [60, 100, 80, 50][i])}%`;
    });
  }
}
tauri.event.listen('recorder-levels', ({ payload }) => showLevels(payload));

// The session the overlay windows draw (rec-live.mjs); each gets all of it whenever it changes.
const OVERLAYS = ['rec-frame', 'rec-ink', 'rec-bar', 'rec-cam'];
const CAM_SCALES = { s: 0.75, m: 1, l: 1.5 };
const fresh = () => ({
  phase: 'idle', count: 0, ms: 0, at: Date.now(), id: null, display: null, target: null, muted: { mic: !s.mic, system: !s.system },
  pen: false, spot: false, cam: false, collapsed: false, penTool: 'stroke', penColor: 'rec', penFade: true, notes: [], noteOpen: false, done: null,
});
let session = fresh();
// What this recording was started with: Deck Rec's options may change while it runs.
let taken = null;
let cancelCountdown = null;

const publish = (labels = OVERLAYS) => Promise.all(labels.map((label) => tauri.event.emitTo(label, 'rec-session', { ...session, settings: s }).catch(() => {})));
tauri.event.listen('rec-ready', ({ payload }) => {
  if (OVERLAYS.includes(payload?.label)) publish([payload.label]);
});

async function overlay(label, options) {
  const result = await invoke('rec_window', { label, show: true, ...options });
  if (result?.error) fail(result.error);
  return result;
}
const hide = (...labels) => Promise.all(labels.map((label) => invoke('rec_window', { label, show: false })));

// A window can straddle displays or have its center in a gap. Use the display with the most of the target.
function targetDisplay(displays, target) {
  let display = displays[0];
  let area = 0;
  for (const candidate of displays) {
    const rect = frameRect(candidate, target);
    if (rect && rect.w * rect.h > area) {
      display = candidate;
      area = rect.w * rect.h;
    }
  }
  return display;
}

// The recorded rectangle and its display, in physical pixels.
async function place(options) {
  const [target, found] = await Promise.all([invoke('recorder_target_rect', { options }), invoke('recorder_sources')]);
  if (target.error || found.error) return { error: target.error ?? found.error };
  const displays = found.monitors.map(({ x, y, width: w, height: h, sf, work }) => ({ x, y, w, h, sf, work }));
  return { target, displays, display: targetDisplay(displays, target) };
}

function showFrame() {
  const { display, target } = session;
  const rect = frameRect(display, target);
  session.frameView = { target, rect };
  return rect ? overlay('rec-frame', { rect, exclude: true, clickThrough: true }) : hide('rec-frame');
}
// Window capture follows the HWND. Keep the frame inside its current on-screen bounds too.
async function followFrame(mine, options) {
  const { displays } = mine;
  let previous = JSON.stringify(mine.frameView);
  while (session === mine && live()) {
    await new Promise((resolve) => setTimeout(resolve, 250));
    if (session !== mine || !live()) break;
    const target = await invoke('recorder_target_rect', { options });
    if (session !== mine || !live()) break;
    const rect = target.error ? null : frameRect(targetDisplay(displays, target), target);
    const view = { target, rect };
    const next = JSON.stringify(view);
    if (next === previous) continue;
    if (JSON.stringify(rect) !== JSON.stringify(mine.frameView.rect)) {
      if (rect) await overlay('rec-frame', { rect, exclude: true, clickThrough: true });
      else await hide('rec-frame');
    }
    previous = next;
    mine.frameView = view;
    if (session === mine && live()) publish(['rec-frame']);
  }
}

function showCam() {
  // The camera alone is the recorded window: it stays where it is.
  if (s.kind === 'camera') return overlay('rec-cam', { exclude: false });
  const bubble = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--size-cam')) * (CAM_SCALES[s.camera.size] ?? 1);
  return overlay('rec-cam', { rect: camRect(session.display, session.target, s.camera.pos, bubble), exclude: false });
}
const showInk = () => overlay('rec-ink', { clickThrough: !(session.pen || session.spot) });
let raising = Promise.resolve();
function raiseOverlays() {
  raising = raising.then(() => invoke('rec_raise', { drawOverCamera: s.bar.drawOverCamera }));
  return raising;
}

// The camera alone: Deck's camera window, 720p in the middle of the screen, recorded as a window.
const cameraSize = (monitor) => ({ width: Math.min(1280, monitor.width), height: Math.min(720, monitor.height) });
async function cameraWindow() {
  const found = await invoke('recorder_sources');
  if (found.error) return found;
  const monitor = found.monitors[s.monitor] ?? found.monitors[0];
  const { width: w, height: h } = cameraSize(monitor);
  const rect = { x: monitor.x + Math.round((monitor.width - w) / 2), y: monitor.y + Math.round((monitor.height - h) / 2), w, h };
  camShown = true;
  syncCamera();
  const shown = await invoke('rec_window', { label: 'rec-cam', show: true, rect, exclude: false });
  return shown?.error ? shown : invoke('rec_hwnd', { label: 'rec-cam' });
}

// Counts s.countdown seconds down in the frame window; false when cancelled.
async function countdown() {
  let cancelled = false;
  let wakeUp = () => {};
  cancelCountdown = () => {
    cancelled = true;
    wakeUp();
  };
  await hide('rec-bar', 'rec-ink');
  await showFrame();
  for (let count = s.countdown; count > 0 && !cancelled; count--) {
    Object.assign(session, { phase: 'countdown', count });
    publish();
    await new Promise((resolve) => {
      wakeUp = resolve;
      setTimeout(resolve, 1000);
    });
  }
  cancelCountdown = null;
  return !cancelled;
}

function abort() {
  session = fresh();
  publish();
  hide('rec-frame');
  invoke('rec_hotkeys', { on: false });
}

// The windows of a running recording; the later ones stay on top.
async function openOverlays() {
  const { x, y, w, h } = session.display;
  await overlay('rec-ink', { rect: { x, y, w, h }, exclude: false, clickThrough: true });
  if (s.frame.style !== 'none' || s.frame.tag) {
    await showFrame();
    if (s.kind === 'window' && taken?.kind === 'window') followFrame(session, taken);
  } else await hide('rec-frame');
  if (session.cam) await showCam();
  else await hide('rec-cam');
  // With the bar off its window still loads, hidden: the note shortcut shows it.
  await overlay('rec-bar', { rect: barRect(session.display, 480, 48), exclude: !s.bar.inVideo, clickThrough: false });
  if (!s.bar.show) await hide('rec-bar');
  // Windows kept from an earlier recording come back in their old order.
  await raiseOverlays();
  publish();
}

// The done card, at the bottom right even with the floating bar off.
async function finish(id) {
  const mine = session;
  const { display, notes } = session;
  Object.assign(session, { phase: 'stopped', pen: false, spot: false, cam: false, noteOpen: false, ms: rec.ms, at: Date.now() });
  invoke('rec_hotkeys', { on: false });
  hide('rec-frame', 'rec-ink', 'rec-cam');
  camShown = false;
  const item = await findRecording(id);
  if (session !== mine) return;
  if (!item || !display) {
    hide('rec-bar');
    session = fresh();
    return publish();
  }
  let height = session.target.h & ~1;
  // As the recorder does it: a source taller than the chosen size is halved.
  while (height > (taken?.height || 2160)) height = Math.floor(height / 2) & ~1;
  session.done = {
    id, name: item.title ?? item.name, duration: item.duration, size: item.size, notes: item.notes ?? notes.length, height,
    sent: false, transcribing: item.transcribing === true,
  };
  // A first size: rec-bar then places its card by what it measures.
  await overlay('rec-bar', { rect: cardRect(display, 448, 200), clickThrough: false });
  publish();
  if (s.sendTo === 'current') sendDone(id);
  if (session.done.transcribing) watchTranscript(id);
}

async function findRecording(id) {
  const result = await invoke('recorder_list');
  if (result.error) fail(t('recordings.error', { error: result.error }));
  return result.recordings?.find((item) => item.id === id) ?? null;
}

async function watchTranscript(id) {
  await new Promise((resolve) => setTimeout(resolve, 1000));
  if (session.done?.id !== id) return;
  const item = await findRecording(id);
  if (session.done?.id !== id) return;
  if (item?.transcribing) return watchTranscript(id);
  session.done.transcribing = false;
  publish();
}

// The main window sends it: it knows the open chat.
async function sendDone(id) {
  try {
    await tauri.event.emitTo('main', 'rec-send', { id });
  } catch (error) {
    return fail(String(error));
  }
  if (session.done?.id !== id) return;
  session.done.sent = true;
  publish();
}

function closeDone() {
  hide('rec-bar');
  session = fresh();
  publish();
}

const live = () => session.phase === 'recording' || session.phase === 'paused';

// A command of the running recording: whether it worked.
async function command(name, args) {
  const result = await invoke(name, args);
  if (result?.error) fail(result.error);
  return result?.error ? null : result;
}

async function setMuted(source, muted) {
  // A source this recording left out stays off.
  if (!taken?.[source] || !await command('recorder_mute', { source, muted })) return;
  session.muted = { ...session.muted, [source]: muted };
  publish();
}

async function setTool(name, on) {
  session[name] = on;
  await showInk();
  await raiseOverlays();
  publish();
}

const ACTIONS = {
  raise: () => live() && raiseOverlays(),
  pause: () => live() && command('recorder_pause', { paused: true }),
  resume: () => live() && command('recorder_pause', { paused: false }),
  stop: () => stopRecording(),
  cancel: () => cancelCountdown?.(),
  mute: ({ source, muted }) => live() && setMuted(source, Boolean(muted)),
  cam: async ({ on }) => {
    // The camera alone cannot hide: it is what records.
    if (!live() || s.kind === 'camera') return;
    session.cam = Boolean(on);
    await (session.cam ? showCam() : hide('rec-cam'));
    // A newly shown camera can change the overlay order.
    if (session.cam) await raiseOverlays();
    publish();
  },
  'cam-migrate': ({ device, id }) => {
    if (!id || s.camera.device !== device) return;
    s.camera.device = id;
    save();
    draw();
    publish();
  },
  pen: ({ on }) => live() && setTool('pen', Boolean(on)),
  spot: ({ on }) => live() && setTool('spot', Boolean(on)),
  'pen-set': (details) => {
    for (const key of ['penTool', 'penColor', 'penFade']) if (details[key] !== undefined) session[key] = details[key];
    publish();
  },
  'note-add': async ({ text }) => {
    if (!live()) return;
    const added = await command('recorder_note_add', { text });
    if (!added) return;
    session.notes = [...session.notes, { id: added.id, ms: added.ms, text: text.trim() }];
    session.noteOpen = false;
    publish();
  },
  'note-close': () => {
    session.noteOpen = false;
    publish();
  },
  'note-delete': async ({ id }) => {
    if (!live() || !await command('recorder_note_delete', { id })) return;
    session.notes = session.notes.filter((other) => other.id !== id);
    publish();
  },
  collapse: ({ on }) => {
    session.collapsed = Boolean(on);
    publish();
  },
  send: ({ id }) => sendDone(id),
  discard: async ({ id }) => {
    const result = await invoke('recorder_delete', { id });
    if (result.error) return fail(t('recordings.delete-failed', { error: result.error }));
    closeDone();
    loadLib();
  },
  reveal: async ({ id }) => {
    const result = await invoke('recorder_reveal', { id });
    if (result?.error) fail(t('rec.reveal.failed', { error: result.error }));
  },
  play: ({ id }) => play(id),
  'close-done': closeDone,
};
tauri.event.listen('rec-action', ({ payload }) => ACTIONS[payload?.action]?.(payload));

const HOTKEYS = {
  stop: () => (cancelCountdown ? cancelCountdown() : stopRecording()),
  pause: () => live() && command('recorder_pause', { paused: session.phase === 'recording' }),
  pen: () => live() && setTool('pen', !session.pen),
  note: () => {
    if (!live()) return;
    // The bar opens its popover when this turns on, so one it closed itself is turned off first.
    if (session.noteOpen) {
      session.noteOpen = false;
      publish();
    }
    session.noteOpen = true;
    publish();
  },
  mic: () => live() && setMuted('mic', !session.muted.mic),
};
tauri.event.listen('rec-hotkey', ({ payload }) => HOTKEYS[payload?.action]?.());

function setState({ state, ms = 0, id = null }) {
  const was = rec.state;
  const last = rec.id;
  rec = { state, ms, at: performance.now(), id };
  if (state === 'stopped' && was !== 'stopped') {
    camShown = false;
    finish(id ?? last);
    loadLib();
    spaceRequest = null;
  } else if (state !== 'stopped' && session.display) {
    Object.assign(session, { phase: state, count: 0, ms, at: Date.now(), id });
    publish();
  }
  drawFooter();
  syncLive();
}
tauri.event.listen('recorder-state', ({ payload }) => setState(payload));

const hideCam = () => {
  camShown = false;
  hide('rec-cam');
  syncCamera();
};

// recorder_start's options from Deck Rec's own; the camera source adds its window.
function recordOptions() {
  // "Original" asks for the largest size: the recorder only halves a source taller than it.
  const options = {
    kind: s.kind, mic: s.mic, micDevice: s.micDevice, micGain: s.micGain, system: s.system, app: s.app, systemGain: s.systemGain,
    fps: s.fps, height: s.height || 2160, clicks: s.clicks, zoom: s.zoom, game: s.game, cursor: s.cursor, noise: s.noise, gate: s.gate, tracks: s.tracks,
  };
  if (s.kind === 'window') options.hwnd = s.hwnd;
  else if (s.kind !== 'camera') options.monitor = s.monitor;
  if (s.kind === 'region') options.rect = s.rect;
  return options;
}

export async function startRecording() {
  if (busy || recording() || !ready()) return false;
  busy = true;
  message = null;
  drawFooter();
  const options = recordOptions();
  if (s.kind === 'camera') {
    const cam = await cameraWindow();
    if (cam?.error) return started(t('recorder.start-failed', { error: cam.error }));
    Object.assign(options, { kind: 'window', hwnd: cam.hwnd });
  }
  // With the local engine and its downloaded voice model, what is said is transcribed while it records.
  let missing = false;
  if (s.transcribe && s.mic && engineOf() === 'local') {
    await checkLocal();
    if (localReady) Object.assign(options, { model: voiceModel(), language: s.language });
    else missing = true;
  }
  let placed = await place(options);
  if (placed.error) return started(t('recorder.start-failed', { error: placed.error }));
  session = Object.assign(fresh(), placed);
  taken = options;
  // Registered before the countdown, so the stop shortcut cancels it.
  const keys = await invoke('rec_hotkeys', { on: true });
  if (keys.error) fail(keys.error);
  if (s.countdown) {
    if (!await countdown()) {
      abort();
      started(null);
      if (camShown) hideCam();
      return false;
    }
    // The target may have moved while it counted.
    placed = await place(options);
    if (!placed.error) Object.assign(session, placed);
  }
  const result = await invoke('recorder_start', { options });
  if (result.error) {
    abort();
    return started(t('recorder.start-failed', { error: result.error }));
  }
  if (!recording()) setState({ state: 'recording', id: result.id ?? null });
  if (session.phase === 'stopped') return started(null);
  Object.assign(session, { phase: rec.state === 'paused' ? 'paused' : 'recording', count: 0, ms: rec.ms, at: Date.now(), id: rec.id ?? result.id ?? null, cam: s.camera.on || s.kind === 'camera' });
  await openOverlays();
  if (s.bar.shrink) windowAction('hide');
  started(null);
  if (missing) note(t('rec.engine.missing-note', { model: voiceModel() }));
  return true;
}

function started(error) {
  busy = false;
  if (error) {
    if (camShown) hideCam();
    message = { text: error, error: true };
  }
  drawFooter();
  return !error;
}

export async function stopRecording() {
  if (busy || !recording()) return false;
  busy = true;
  drawFooter();
  const result = await invoke('recorder_stop');
  busy = false;
  if (result.error) {
    message = { text: t('recorder.stop-failed', { error: result.error }), error: true };
    // A stop that failed sends no 'stopped' event: the overlays close here, and Deck Rec shows why.
    const now = await invoke('recorder_state');
    if (now.recording === false) setState({ state: 'stopped' });
    invoke('rec_open', {});
  }
  // What closes with the recording runs on the 'recorder-state' stopped event (setState).
  drawFooter();
  return !result.error;
}
$('recbtn').onclick = () => (recording() ? stopRecording() : startRecording());

// Recordings.
const SORTS = {
  newest: (a, b) => (b.started ?? 0) - (a.started ?? 0),
  longest: (a, b) => (b.duration ?? 0) - (a.duration ?? 0),
  largest: (a, b) => (b.size ?? 0) - (a.size ?? 0),
};
async function loadLib() {
  if (!lib) $('grid').replaceChildren(emptyState(t('recordings.loading')));
  const result = await invoke('recorder_list');
  if (result.error) {
    lib = null;
    $('lib-count').textContent = '';
    $('lib-summary').textContent = '';
    return $('grid').replaceChildren(emptyState(t('recordings.error', { error: result.error }), loadLib));
  }
  lib = result;
  drawLib();
}
function drawLib() {
  if (!lib) return;
  const items = [...lib.recordings].sort(SORTS[$('lib-sort').value]);
  $('lib-count').textContent = items.length;
  $('lib-summary').textContent = tp('rec.lib.count', items.length, { size: sizeText(items.reduce((sum, item) => sum + (item.size ?? 0), 0)) });
  $('grid').replaceChildren(...(items.length ? items.map(clip) : [emptyState(t('rec.lib.empty'), () => setTab('rec'), t('rec.record'))]));
}
$('lib-sort').onchange = drawLib;

const midnight = (date) => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
function when(ms) {
  const date = new Date(ms);
  const time = date.toLocaleTimeString(currentLanguage(), { timeStyle: 'short' });
  const days = Math.round((midnight(new Date()) - midnight(date)) / 86400000);
  if (days === 0) return t('rec.clip.today', { time });
  if (days === 1) return t('rec.clip.yesterday', { time });
  return date.toLocaleDateString(currentLanguage(), { day: 'numeric', month: 'short' });
}

function clip(item) {
  const article = $('clip').content.firstElementChild.cloneNode(true);
  applyI18n(article);
  const image = article.querySelector('img');
  if (item.thumbnail) image.src = item.thumbnail;
  else image.hidden = true;
  article.querySelector('.clip__dur').textContent = clipTime(item.duration ?? 0);
  article.querySelector('.clip__name').textContent = item.title ?? item.name ?? item.id;
  const meta = article.querySelector('.clip__meta');
  meta.textContent = [item.started ? when(item.started) : '', sizeText(item.size ?? 0)].filter(Boolean).join(' · ');
  if (item.notes) meta.append(node('span', 'rx-chip', tp('rec.clip.notes', item.notes)));
  // The main window sends it: it knows the open chat.
  article.querySelector('[data-act="send"]').onclick = () => tauri.event.emitTo('main', 'rec-send', { id: item.id })
    .then(() => note(t('rec.clip.sending')), (error) => fail(String(error)));
  article.querySelector('[data-act="play"]').onclick = () => play(item.id);
  article.querySelector('[data-act="reveal"]').onclick = async () => {
    const result = await invoke('recorder_reveal', { id: item.id });
    if (result?.error) fail(t('rec.reveal.failed', { error: result.error }));
  };
  article.querySelector('[data-act="delete"]').onclick = (event) => removeClip(item, article, event.currentTarget);
  return article;
}

async function play(id) {
  const result = await invoke('recorder_play', { id });
  if (result?.error) fail(t('rec.clip.play.failed', { error: result.error }));
}

function askDelete() {
  const dialog = $('confirm-dialog');
  dialog.returnValue = ''; // Esc and the backdrop leave the last value in place.
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener('close', () => resolve(dialog.returnValue === 'ok'), { once: true });
  });
}

async function removeClip(item, article, button) {
  if (!await askDelete()) return;
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  const result = await invoke('recorder_delete', { id: item.id });
  button.removeAttribute('aria-busy');
  button.disabled = false;
  if (result.error) return fail(t('recordings.delete-failed', { error: result.error }));
  const index = [...$('grid').children].indexOf(article);
  lib.recordings = lib.recordings.filter((other) => other.id !== item.id);
  drawLib();
  const clips = $('grid').children;
  (clips[Math.min(index, clips.length - 1)]?.querySelector('button') ?? $('lib-folder')).focus();
}

$('lib-folder').onclick = async () => {
  const result = await invoke('recorder_open_folder');
  if (result?.error) fail(t('rec.reveal.failed', { error: result.error }));
};

// The folder recordings go to: shown by its last two parts, changed with a folder picker.
async function loadFolder() {
  const result = await invoke('recorder_folder');
  if (result.error) {
    $('disk-space').textContent = t('rec.space.unavailable');
    return;
  }
  folder = result.folder;
  drawFolder();
}
async function refreshSpace(force = false) {
  if (!folder) return;
  const monitor = sources?.monitors[s.monitor];
  const size = { monitor, window: shotSize, region: s.rect, camera: monitor && cameraSize(monitor) }[s.kind];
  const { fps, height, game, mic, system, tracks } = recordOptions();
  const options = { fps, height, game, mic, system, tracks, width: size?.width, sourceHeight: size?.height };
  const key = JSON.stringify([folder, options]);
  if (!force && key === spaceRequest?.key) return;
  const request = spaceRequest = { key };
  $('disk-space').textContent = t('common.loading');
  const result = await invoke('recorder_space', { options });
  if (spaceRequest !== request) return;
  $('disk-space').textContent = result.error
    ? t('rec.space.unavailable')
    : spaceText(result.bytes, result.seconds, s.height);
}

function drawFolder() {
  refreshSpace(true);
  const button = $('folder');
  button.replaceChildren(button.querySelector('svg'), folder ? folder.split(/[\\/]/).filter(Boolean).slice(-2).join('\\') : '');
  button.dataset.tip = [t('rec.folder.change'), folder].filter(Boolean).join('\n');
}
$('folder').onclick = async () => {
  const picked = await invoke('plugin:dialog|open', { options: { directory: true, defaultPath: folder ?? undefined } });
  if (picked?.error) return fail(t('rec.folder.failed', { error: picked.error }));
  if (typeof picked !== 'string') return;
  const result = await invoke('recorder_set_folder', { folder: picked });
  if (result.error) return fail(t('rec.folder.failed', { error: result.error }));
  folder = result.folder ?? picked;
  drawFolder();
  loadLib();
};

// Select area: a snapshot of the screen; the rectangle, kept to the chosen ratio, is converted to screen pixels.
const areaDialog = $('area-dialog');
let areaShot = null;
let areaDraft = null;

function drawAreaMark(from, to, box, done) {
  const ratio = RATIOS[s.ratio];
  let width = Math.abs(to.x - from.x);
  let height = Math.abs(to.y - from.y);
  if (ratio && width / ratio > height) width = height * ratio;
  else if (ratio) height = width / ratio;
  const left = to.x < from.x ? from.x - width : from.x;
  const top = to.y < from.y ? from.y - height : from.y;
  const mark = $('area-mark');
  Object.assign(mark.style, { left: `${left}px`, top: `${top}px`, width: `${width}px`, height: `${height}px` });
  mark.hidden = false;
  if (!done) return;
  const image = $('area-image');
  const scale = image.naturalWidth / box.width;
  const [x, y] = [Math.round(left * scale), Math.round(top * scale)];
  const rect = { x, y, width: Math.min(Math.round(width * scale), image.naturalWidth - x), height: Math.min(Math.round(height * scale), image.naturalHeight - y) };
  areaDraft = rect.width < 16 || rect.height < 16 ? null : rect;
  mark.hidden = !areaDraft;
  $('area-use').disabled = !areaDraft;
}

// A new ratio trims the chosen area around its center.
function fitArea() {
  const ratio = RATIOS[s.ratio];
  if (!ratio || !s.rect) return;
  const { x, y, width, height } = s.rect;
  const [w, h] = [Math.round(Math.min(width, height * ratio)), Math.round(Math.min(height, width / ratio))];
  s.rect = { x: x + Math.floor((width - w) / 2), y: y + Math.floor((height - h) / 2), width: w, height: h };
}

$('area-stage').onpointerdown = (event) => {
  if (event.button !== 0 || !areaShot) return;
  const stage = event.currentTarget;
  const box = $('area-image').getBoundingClientRect();
  const at = (pointer) => ({ x: Math.min(Math.max(pointer.clientX - box.left, 0), box.width), y: Math.min(Math.max(pointer.clientY - box.top, 0), box.height) });
  const from = at(event);
  event.preventDefault();
  stage.setPointerCapture(event.pointerId);
  stage.onpointermove = (move) => drawAreaMark(from, at(move), box, false);
  stage.onpointerup = stage.onpointercancel = (up) => {
    stage.onpointermove = stage.onpointerup = stage.onpointercancel = null;
    drawAreaMark(from, at(up), box, true);
  };
};

async function loadArea() {
  areaShot = null;
  areaDraft = null;
  $('area-use').disabled = true;
  $('area-mark').hidden = true;
  $('area-stage').hidden = true;
  $('area-state').replaceChildren(emptyState(t('recordings.loading')));
  const shot = await invoke('recorder_snapshot', { monitor: s.monitor });
  if (!areaDialog.open) return;
  if (shot.error) return $('area-state').replaceChildren(emptyState(t('rec.preview.failed', { error: shot.error }), loadArea));
  const image = $('area-image');
  image.src = `data:image/png;base64,${shot.png}`;
  try {
    await image.decode();
  } catch (error) {
    return $('area-state').replaceChildren(emptyState(t('rec.preview.failed', { error: String(error) }), loadArea));
  }
  areaShot = shot;
  $('area-state').replaceChildren();
  $('area-stage').hidden = false;
}

$('area').onclick = () => {
  areaDialog.showModal();
  loadArea();
};
$('area-cancel').onclick = () => areaDialog.close();
$('area-use').onclick = () => {
  s.rect = areaDraft;
  areaDialog.close();
  changed();
};

for (const bars of $$('.bars')) bars.replaceChildren(...Array.from({ length: 14 }, () => node('i')));
for (const vu of $$('.vu')) vu.replaceChildren(...Array.from({ length: 28 }, () => node('i')));
const now = await invoke('recorder_state');
if (now.recording) {
  rec = { state: now.paused ? 'paused' : 'recording', ms: now.ms ?? 0, at: performance.now(), id: now.id ?? null };
  // Reloaded mid-recording (a language change): the session is rebuilt from the saved options, without its notes.
  taken = recordOptions();
  const placed = s.kind === 'camera' ? { error: true } : await place(taken);
  if (!placed.error) {
    Object.assign(session, placed, { phase: rec.state, ms: rec.ms, at: Date.now(), id: rec.id, cam: s.camera.on });
    session.muted = { mic: !s.mic || now.muted?.mic === true, system: !s.system || now.muted?.system === true };
    invoke('rec_hotkeys', { on: true });
    openOverlays();
  }
}
setTab(new URLSearchParams(location.search).get('tab') === 'lib' ? 'lib' : 'rec', false);
draw();
checkLocal();
addEventListener('focus', checkLocal);
showLevels(null);
loadSources();
loadCameras();
loadFolder();
loadLib();
