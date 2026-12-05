// Deck Rec's ink window: the pen and the spotlight over the recorded screen. It is in the video, and Deck Rec keeps it
// click-through unless one of them needs it.
import { $, act, invoke, joinSession, startPage, tauri } from './rec-live.mjs';

const FADE_AFTER = 3000;
const ink = $('ink');
const spot = $('spot');
const still = matchMedia('(prefers-reduced-motion: reduce)');
let session = null;
let drawing = null;
let spotting = false;

function remove(mark) {
  clearTimeout(mark.fade);
  mark.remove();
}
const clear = () => {
  drawing = null;
  [...ink.children].forEach(remove);
};
function undo() {
  const mark = ink.lastElementChild;
  if (!mark) return;
  if (mark === drawing?.mark) drawing = null;
  remove(mark);
}

function fade(mark) {
  if (still.matches) return mark.remove();
  mark.toggleAttribute('data-fading', true);
  mark.addEventListener('transitionend', () => mark.remove(), { once: true });
  // A throttled window may never end the transition.
  setTimeout(() => mark.remove(), 1000);
}
function finish() {
  if (!drawing) return;
  const { mark } = drawing;
  drawing = null;
  if (session?.penFade) mark.fade = setTimeout(fade, FADE_AFTER, mark);
}

// The arrow's head is the preview's two short strokes back from the tip.
function arrow([x1, y1], [x2, y2]) {
  const back = Math.atan2(y1 - y2, x1 - x2);
  const barb = (turn) => `M${x2} ${y2} L${x2 + 16 * Math.cos(back + turn)} ${y2 + 16 * Math.sin(back + turn)}`;
  return `M${x1} ${y1} L${x2} ${y2} ${barb(0.5)} ${barb(-0.5)}`;
}
function shape(tool, start, [x, y], path) {
  if (tool === 'arrow') return arrow(start, [x, y]);
  if (tool === 'box') return `M${start[0]} ${start[1]} H${x} V${y} H${start[0]} Z`;
  return `${path} L${x} ${y}`;
}

// A click activates this window, which brings it over the camera and the bar.
addEventListener('pointerdown', () => invoke('rec_raise'));

ink.addEventListener('pointerdown', (event) => {
  if (!session?.pen || event.button !== 0) return;
  finish();
  ink.setPointerCapture(event.pointerId);
  const mark = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  const start = [event.clientX, event.clientY];
  // A click without a drag leaves a dot: a line of no length with round caps.
  const path = `M${start[0]} ${start[1]} l0 0`;
  mark.dataset.tool = session.penTool;
  mark.style.stroke = `var(--color-${session.penColor})`;
  mark.setAttribute('d', path);
  ink.append(mark);
  drawing = { mark, start, path };
});
ink.addEventListener('pointermove', (event) => {
  if (!drawing) return;
  const { mark, start, path } = drawing;
  const next = shape(mark.dataset.tool, start, [event.clientX, event.clientY], path);
  if (mark.dataset.tool === 'stroke' || mark.dataset.tool === 'marker') drawing.path = next;
  mark.setAttribute('d', next);
});
ink.addEventListener('pointerup', finish);
ink.addEventListener('pointercancel', finish);

addEventListener('keydown', (event) => {
  if (event.key === 'Escape') {
    if (session?.pen) act('pen', { on: false });
    if (session?.spot) act('spot', { on: false });
  } else if (event.ctrlKey && event.key.toLowerCase() === 'z') {
    event.preventDefault();
    undo();
  }
});

// A click-through window gets no pointer events, so the spotlight asks where the cursor is, once a frame.
async function follow() {
  if (spotting) return;
  spotting = true;
  const here = tauri.window.getCurrentWindow();
  try {
    const origin = await here.innerPosition();
    while (session?.spot) {
      const cursor = await tauri.window.cursorPosition();
      const [x, y] = [cursor.x - origin.x, cursor.y - origin.y].map((n) => n / devicePixelRatio - spot.offsetWidth / 2);
      spot.style.translate = `${x}px ${y}px`;
      await new Promise(requestAnimationFrame);
    }
  } finally {
    spotting = false;
  }
}

function draw(next) {
  session = next;
  document.body.toggleAttribute('data-pen', Boolean(next.pen));
  spot.hidden = !next.spot;
  if (!next.pen) finish();
  if (next.phase === 'stopped') clear();
  if (next.spot) follow();
}

await startPage();
await tauri.event.listen('rec-ink-cmd', ({ payload }) => {
  if (payload?.cmd === 'undo') undo();
  else if (payload?.cmd === 'clear') clear();
});
await joinSession(draw);
