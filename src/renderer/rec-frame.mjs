// Deck Rec's click-through frame, REC tag and countdown stay inside the captured bounds and out of the video.
import { $, clock, elapsed, joinSession, paintFrameImage, startPage } from './rec-live.mjs';
import { t } from './i18n.mjs';

const area = $('area');
const frame = $('frame');
const tag = $('tag');
const count = $('count');
let session = null;

function drawTag() {
  if (tag.hidden) return;
  tag.textContent = t(session.phase === 'paused' ? 'rec.live.paused' : 'rec.live.tag', { time: clock(elapsed(session)) });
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
  const view = session.frameView;
  paintFrameImage($('frame-image'), session.settings.frame, view?.target, view?.rect);
  tag.hidden = !tagged || session.phase === 'countdown';
  drawTag();
}

setInterval(drawTag, 250);

await startPage();
await joinSession(draw);
