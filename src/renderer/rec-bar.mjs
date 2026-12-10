// Deck Rec's bar window: the floating mini bar with the pen's toolbar and the notes under it, and the done card once the
// recording stops. It draws the session Deck Rec sends and sends its buttons back; the window follows its content's size.
import { $, act, cardRect, clock, elapsed, invoke, joinSession, meterPosition, paintLvl, sizeText, startPage, tauri } from './rec-live.mjs';
import { t, tp } from './i18n.mjs';

const stack = $('stack');
const text = $('note-text');
const here = tauri.window.getCurrentWindow();
let session = null;
let noteOpen = false;
let confirming = false;
let recordingId = null;
let notesDrawn = '';
let sized = null;
let fitting = Promise.resolve();

const live = () => session?.phase === 'recording' || session?.phase === 'paused';
const done = () => (session?.phase === 'stopped' ? session.done : null);
const barShown = () => session?.settings?.bar?.show !== false;
const ink = (cmd) => tauri.event.emitTo('rec-ink', 'rec-ink-cmd', { cmd }).catch(() => {});

// Keep the main bar under the pointer when the stack changes size. Flip the secondary controls when
// they have more room above, then clamp the whole window to the work area of the screen it is on.
async function fit() {
  if (stack.hidden) return;
  if (done()) {
    const rect = cardRect(session.display, stack.offsetWidth, stack.offsetHeight);
    if (sized?.card && Object.keys(rect).every((key) => rect[key] === sized.card[key])) return;
    sized = { card: rect };
    await invoke('rec_window', { label: 'rec-bar', show: true, rect });
    return;
  }
  if (!(barShown() || noteOpen)) return;
  const monitor = await tauri.window.currentMonitor();
  const at = await here.innerPosition();
  if (!live() || !(barShown() || noteOpen)) return;
  const { workArea } = monitor ?? {};
  const { work } = session.display;
  const left = workArea?.position.x ?? work.x;
  const top = workArea?.position.y ?? work.y;
  const availableWidth = workArea?.size.width ?? work.w;
  const availableHeight = workArea?.size.height ?? work.h;
  const scale = devicePixelRatio;
  const mini = $('mini');
  const center = at.x + innerWidth * scale / 2;
  const anchor = at.y + (sized?.miniOffset ?? mini.offsetTop) * scale;

  stack.style.maxWidth = '';
  stack.removeAttribute('data-compact');
  const reach = stack.offsetWidth * scale / 2;
  stack.toggleAttribute('data-compact', center - reach < left || center + reach > left + availableWidth);
  stack.style.maxWidth = `${Math.floor(availableWidth / scale)}px`;
  stack.style.maxHeight = `${Math.floor(availableHeight / scale)}px`;
  stack.removeAttribute('data-above');
  const below = (stack.offsetHeight - mini.offsetTop) * scale;
  const above = anchor - top;
  const roomBelow = top + availableHeight - anchor;
  stack.toggleAttribute('data-above', below > roomBelow && above > roomBelow);

  const miniOffset = mini.offsetTop;
  const w = Math.round(stack.offsetWidth * scale);
  const h = Math.round(stack.offsetHeight * scale);
  const x = Math.round(Math.max(left, Math.min(center - w / 2, left + availableWidth - w)));
  const y = Math.round(Math.max(top, Math.min(anchor - miniOffset * scale, top + availableHeight - h)));
  sized = { miniOffset };
  if (at.x === x && at.y === y && Math.abs(innerWidth * scale - w) <= 1 && Math.abs(innerHeight * scale - h) <= 1) return;
  await invoke('rec_window', { label: 'rec-bar', show: true, rect: { x, y, w, h } });
}
const refit = () => {
  fitting = fitting.then(fit).catch(() => {});
};
new ResizeObserver(refit).observe(stack);
addEventListener('resize', refit);
let moved;
await here.onMoved(() => {
  clearTimeout(moved);
  moved = setTimeout(() => { if (live()) refit(); }, 150);
});

function tick() {
  if (!live()) return;
  const time = clock(elapsed(session));
  $('clock').textContent = time;
  $('note-at').textContent = t('rec.note.at', { time });
}
setInterval(tick, 250);

// A hidden window shown again takes the focus, which a note opened by its hotkey needs; Windows allows it right after
// the hotkey.
async function focusNote() {
  if (!document.hasFocus()) {
    await invoke('rec_window', { label: 'rec-bar', show: false });
    await invoke('rec_window', { label: 'rec-bar', show: true });
  }
  text.focus();
}

function setNote(open) {
  if (open === noteOpen) return;
  noteOpen = open;
  $('notepop').hidden = !open;
  $('note').setAttribute('aria-pressed', open);
  if (open) {
    tick();
    focusNote();
    return;
  }
  text.value = '';
  // The bar is off in the settings: it showed only for the note.
  if (live() && !barShown()) invoke('rec_window', { label: 'rec-bar', show: false });
}

// Closed from this window: Deck Rec's session has to know.
function closeNote() {
  setNote(false);
  act('note-close');
}

function addNote() {
  const note = text.value.trim();
  if (!note) return text.focus();
  act('note-add', { text: note });
  closeNote();
}

function drawNotes(notes) {
  const next = JSON.stringify(notes);
  $('notes').hidden = !live() || !notes.length;
  if (next === notesDrawn) return;
  notesDrawn = next;
  $('notes').replaceChildren(...notes.map((note) => {
    const row = document.createElement('div');
    row.className = 'note';
    row.innerHTML = '<b></b><span></span><button class="btn btn--icon btn--ghost note__x" type="button"><svg class="icon icon--sm"><use href="#r-x"/></svg></button>';
    row.querySelector('b').textContent = clock(note.ms);
    row.querySelector('span').textContent = note.text;
    const remove = row.querySelector('button');
    remove.setAttribute('aria-label', t('rec.note.delete'));
    remove.dataset.tip = t('rec.note.delete');
    remove.onclick = () => act('note-delete', { id: note.id });
    return row;
  }));
}

function drawBar() {
  const paused = session.phase === 'paused';
  const mini = $('mini');
  mini.toggleAttribute('data-paused', paused);
  mini.toggleAttribute('data-collapsed', Boolean(session.collapsed));
  const pause = $('pause');
  pause.querySelector('use').setAttribute('href', paused ? '#r-play' : '#r-pause');
  pause.setAttribute('aria-label', t(paused ? 'rec.bar.resume' : 'rec.bar.pause'));
  pause.dataset.tip = t(paused ? 'rec.bar.resume.tip' : 'rec.bar.pause');
  for (const button of document.querySelectorAll('[data-mute]')) {
    const muted = Boolean(session.muted?.[button.dataset.mute]);
    button.setAttribute('aria-pressed', !muted);
    button.toggleAttribute('data-off', muted);
    if (muted) paintLvl(button.querySelector('.lvl'), 0);
  }
  $('camtog').setAttribute('aria-pressed', Boolean(session.cam));
  $('pen').setAttribute('aria-pressed', Boolean(session.pen));
  $('spot').setAttribute('aria-pressed', Boolean(session.spot));
  const collapse = $('collapse');
  collapse.querySelector('use').setAttribute('href', session.collapsed ? '#r-expand' : '#r-collapse');
  collapse.dataset.tip = t(session.collapsed ? 'rec.bar.expand.tip' : 'rec.bar.collapse.tip');
  $('sub').hidden = !session.pen;
  for (const swatch of document.querySelectorAll('[data-color]')) swatch.setAttribute('aria-pressed', swatch.dataset.color === session.penColor);
  for (const radio of document.querySelectorAll('input[name="tool"]')) radio.checked = radio.value === session.penTool;
  $('fade').checked = Boolean(session.penFade);
  tick();
}

async function loadThumb(id) {
  const result = await invoke('recorder_list');
  const thumbnail = result.recordings?.find((item) => item.id === id)?.thumbnail;
  // No thumbnail leaves the placeholder.
  if (!thumbnail || recordingId !== id) return;
  $('done-thumb').src = thumbnail;
  $('done-thumb').hidden = false;
  $('done-desk').hidden = true;
}

function setConfirming(on) {
  confirming = on;
  $('done-acts').hidden = on;
  $('discard-message').hidden = !on;
  $('discard-acts').hidden = !on;
}

function drawDone(card) {
  if (card.id !== recordingId) {
    recordingId = card.id;
    setConfirming(false);
    $('done-thumb').hidden = true;
    $('done-desk').hidden = false;
    loadThumb(card.id);
  }
  const length = clock(card.duration ?? 0);
  $('done-dur').textContent = length;
  $('done-meta').textContent = [length, card.height ? `${card.height}p` : '', card.notes ? tp('rec.done.notes', card.notes) : '', sizeText(card.size ?? 0)].filter(Boolean).join(' · ');
  for (const element of document.querySelectorAll('[data-transcribing]')) element.hidden = !card.transcribing;
  const send = $('send');
  send.hidden = session.settings?.sendTo === 'none';
  send.disabled = Boolean(card.sent);
  $('send-label').textContent = t(card.sent ? 'rec.done.sent' : 'rec.done.send');
}

function draw(next) {
  const asked = Boolean(session?.noteOpen);
  session = next;
  const card = done();
  stack.hidden = !live() && !card;
  stack.toggleAttribute('data-done', Boolean(card));
  if (card) {
    stack.removeAttribute('data-above');
    stack.removeAttribute('data-compact');
    stack.style.maxWidth = '';
    stack.style.maxHeight = '';
  }
  $('mini').hidden = !live();
  $('done').hidden = !card;
  if (!live()) {
    setNote(false);
    $('sub').hidden = true;
    sized = null;
  }
  drawNotes(live() ? next.notes ?? [] : []);
  if (live()) {
    drawBar();
    // Only a change from Deck Rec (its hotkey) opens or closes the note: Cancel here is not undone by the next session.
    if (Boolean(next.noteOpen) !== asked) setNote(Boolean(next.noteOpen));
  }
  if (card) drawDone(card);
  else recordingId = null;
  refit();
}

$('grip').addEventListener('mousedown', (event) => {
  if (event.button === 0) here.startDragging();
});
$('pause').onclick = () => act(session.phase === 'paused' ? 'resume' : 'pause');
$('stop').onclick = () => act('stop');
for (const button of document.querySelectorAll('[data-mute]')) {
  button.onclick = () => act('mute', { source: button.dataset.mute, muted: !session.muted?.[button.dataset.mute] });
}
$('camtog').onclick = () => act('cam', { on: !session.cam });
$('pen').onclick = () => act('pen', { on: !session.pen });
$('spot').onclick = () => act('spot', { on: !session.spot });
$('note').onclick = () => (noteOpen ? closeNote() : setNote(true));
$('collapse').onclick = () => act('collapse', { on: !session.collapsed });

for (const swatch of document.querySelectorAll('[data-color]')) swatch.onclick = () => act('pen-set', { penColor: swatch.dataset.color });
for (const radio of document.querySelectorAll('input[name="tool"]')) radio.onchange = () => act('pen-set', { penTool: radio.value });
$('fade').onchange = () => act('pen-set', { penFade: $('fade').checked });
$('undo').onclick = () => ink('undo');
$('clear').onclick = () => ink('clear');

$('note-cancel').onclick = closeNote;
$('note-add').onclick = addNote;
$('notepop').addEventListener('keydown', (event) => {
  if (event.key === 'Escape') closeNote();
  else if (event.key === 'Enter' && event.target === text && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    addNote();
  }
});
addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && confirming) {
    setConfirming(false);
    $('discard').focus();
  } else if (session?.pen && event.ctrlKey && event.key.toLowerCase() === 'z' && event.target !== text) {
    event.preventDefault();
    ink('undo');
  }
});

$('discard').onclick = () => {
  setConfirming(true);
  $('discard-cancel').focus();
};
$('discard-cancel').onclick = () => {
  setConfirming(false);
  $('discard').focus();
};
$('discard-ok').onclick = () => act('discard', { id: recordingId });
$('reveal').onclick = () => act('reveal', { id: recordingId });
$('play').onclick = () => act('play', { id: recordingId });
$('send').onclick = () => {
  $('send').disabled = true; // The next session says whether it was sent.
  act('send', { id: recordingId });
};
$('done-x').onclick = () => act('close-done');

await startPage();
const [before, after = ''] = t('rec.note.hint').split('{key}');
const key = document.createElement('kbd');
key.textContent = 'Enter';
$('note-hint').replaceChildren(before, key, after);
await tauri.event.listen('recorder-levels', ({ payload }) => {
  for (const button of document.querySelectorAll('[data-mute]')) {
    const source = button.dataset.mute;
    paintLvl(button.querySelector('.lvl'), session?.muted?.[source] ? 0 : meterPosition(payload?.[source] ?? 0));
  }
});
await joinSession(draw);
