// Deck Rec's camera window: the bubble over the screen, dragged anywhere, or the whole window for a camera-only
// recording. It is in the video.
import { $, act, CAM_PAD, invoke, joinSession, openCamera, startPage, tauri } from './rec-live.mjs';

const SCALES = { s: 0.75, m: 1, l: 1.5 };
const cam = $('cam');
const video = $('video');
// The device asked for; null while the window is hidden.
let wanted = null;
let request = 0;
let sized = null;

// SVG elements have no `hidden` property, only the attribute.
function showFailed(failed) {
  video.hidden = failed;
  $('failed').toggleAttribute('hidden', !failed);
}

function stop() {
  video.srcObject?.getTracks().forEach((track) => track.stop());
  video.srcObject = null;
}

async function capture(device) {
  if (device === wanted) return;
  wanted = device;
  const mine = ++request;
  const current = () => request === mine;
  stop();
  showFailed(false);
  if (device === null) return;
  try {
    const stream = await openCamera(device, current, (id) => {
      wanted = id;
      act('cam-migrate', { device, id });
    });
    if (!stream) return;
    if (!current()) return stream.getTracks().forEach((track) => track.stop());
    stop();
    video.srcObject = stream;
    // Unplugged while it runs.
    stream.getVideoTracks()[0].addEventListener('ended', () => { if (current()) showFailed(true); });
  } catch {
    if (current()) showFailed(true);
  }
}

function resize(size) {
  if (size === sized) return;
  sized = size;
  if (size === null) return;
  const bubble = parseFloat(getComputedStyle(cam).getPropertyValue('--size-cam')) * (SCALES[size] ?? 1);
  invoke('rec_size', { width: bubble + 2 * CAM_PAD, height: bubble + 2 * CAM_PAD });
}

function draw({ phase, cam: on, settings }) {
  const full = settings.kind === 'camera';
  const shown = (full || on) && phase !== 'stopped' && phase !== 'idle';
  cam.hidden = !shown;
  cam.toggleAttribute('data-full', full);
  cam.dataset.shape = settings.camera.shape;
  // A hidden window forgets its size: rec.mjs may place it anew before it shows again.
  resize(shown && !full ? String(settings.camera.size).toLowerCase() : null);
  capture(shown ? settings.camera.device ?? '' : null);
}

cam.addEventListener('pointerdown', (event) => {
  if (event.button !== 0 || cam.hasAttribute('data-full')) return;
  tauri.window.getCurrentWindow().startDragging().finally(() => act('raise'));
});

await startPage();
await joinSession(draw);
