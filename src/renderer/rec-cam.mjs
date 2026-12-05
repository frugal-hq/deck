// Deck Rec's camera window: the bubble over the screen, dragged anywhere, or the whole window for a camera-only
// recording. It is in the video.
import { $, CAM_PAD, invoke, joinSession, startPage, tauri } from './rec-live.mjs';

const SCALES = { s: 0.75, m: 1, l: 1.5 };
const cam = $('cam');
const video = $('video');
// The device asked for; null while the window is hidden.
let wanted = null;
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
  stop();
  showFailed(false);
  if (device === null) return;
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ video: device ? { deviceId: { exact: device } } : true });
    if (wanted !== device) return stream.getTracks().forEach((track) => track.stop());
    stop();
    video.srcObject = stream;
    // Unplugged while it runs.
    stream.getVideoTracks()[0].addEventListener('ended', () => showFailed(true));
  } catch {
    if (wanted === device) showFailed(true);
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
  if (event.button === 0 && !cam.hasAttribute('data-full')) tauri.window.getCurrentWindow().startDragging();
});

await startPage();
await joinSession(draw);
