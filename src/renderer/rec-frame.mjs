// Deck Rec's frame window: the frame around the recorded target, its REC tag and the countdown. Out of the video and
// click-through; rec.mjs places it at the target grown by these margins, in CSS pixels (times display.sf), per
// settings.frame.style, the same with the tag on or off:
// {"none":{"left":6,"top":36,"right":6,"bottom":6},"corners":{"left":6,"top":26,"right":6,"bottom":6},
//  "glow":{"left":30,"top":30,"right":30,"bottom":30},"image":{"left":14,"top":36,"right":14,"bottom":14}}
// 30 for the glow: its 6px inset and its 24px blur.
import { $, clock, elapsed, frameImage, joinSession, startPage } from './rec-live.mjs';
import { t } from './i18n.mjs';

const MARGINS = {
  none: { left: 6, top: 36, right: 6, bottom: 6 },
  corners: { left: 6, top: 26, right: 6, bottom: 6 },
  glow: { left: 30, top: 30, right: 30, bottom: 30 },
  image: { left: 14, top: 36, right: 14, bottom: 14 },
};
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

// A target at its screen's edge (a whole monitor) leaves no room outside it: that side of the frame moves inside.
function place(style) {
  const { display, target } = session;
  const room = {
    left: target.x - display.x,
    top: target.y - display.y,
    right: display.x + display.w - target.x - target.w,
    bottom: display.y + display.h - target.y - target.h,
  };
  const reach = style === 'image' ? 14 : 6;
  for (const [side, margin] of Object.entries(MARGINS[style])) {
    area.style[side] = `${margin + Math.max(0, reach - room[side] / display.sf)}px`;
  }
  // The preview's tag sits 26px above the target, 36px with no frame or an image.
  tag.toggleAttribute('data-inside', room.top / display.sf < (style === 'none' || style === 'image' ? 36 : 26));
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
  place(style);
  drawImage();
  tag.hidden = !tagged || session.phase === 'countdown';
  drawTag();
}

setInterval(drawTag, 250);

await startPage();
await joinSession(draw);
