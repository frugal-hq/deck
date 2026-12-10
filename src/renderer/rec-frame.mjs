// Deck Rec's click-through frame, REC tag and countdown stay inside the captured bounds and out of the video.
import { $, clock, elapsed, frameImage, joinSession, startPage } from './rec-live.mjs';
import { t } from './i18n.mjs';

const area = $('area');
const frame = $('frame');
const tag = $('tag');
const count = $('count');
let session = null;
let imageKey = null;

function drawTag() {
  if (tag.hidden) return;
  tag.textContent = t(session.phase === 'paused' ? 'rec.live.paused' : 'rec.live.tag', { time: clock(elapsed(session)) });
}

async function drawImage() {
  const { style, image } = session.settings.frame;
  const key = style === 'image' ? JSON.stringify(image) : null;
  if (key === imageKey) return;
  imageKey = key;
  // With no stored PNG the preview's stripes stay.
  const url = key === null ? null : await frameImage();
  if (imageKey === key) frame.style.borderImageSource = url ? `url("${url}")` : '';
}

function drawCount() {
  count.hidden = session.phase !== 'countdown';
  const number = $('number');
  const text = count.hidden ? '' : String(session.count);
  if (number.textContent === text) return;
  // A new element runs the tick's animation again.
  const next = number.cloneNode();
  next.textContent = text;
  number.replaceWith(next);
}

function draw(next) {
  session = next;
  area.hidden = !['countdown', 'recording', 'paused'].includes(session.phase);
  drawCount();
  if (area.hidden) return;
  const { style, color, tag: tagged } = session.settings.frame;
  frame.dataset.f = style;
  // A token name (rec, accent, cool, ink) or any CSS color.
  document.documentElement.style.setProperty('--frame-color', CSS.supports('color', color) ? color : `var(--color-${color})`);
  drawImage();
  tag.hidden = !tagged || session.phase === 'countdown';
  drawTag();
}

setInterval(drawTag, 250);

await startPage();
await joinSession(draw);
