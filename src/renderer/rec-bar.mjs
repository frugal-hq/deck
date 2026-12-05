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

// The window takes its content's size. A change of width keeps the center, so the toolbar does not slide away from
// the pointer; the done card stays at the bottom right.
async function fit() {
  if (stack.hidden) return;
  const [width, height] = [stack.offsetWidth, stack.offsetHeight];
  if (done()) {
    sized = { width, height };
    await invoke('rec_window', { label: 'rec-bar', show: true, rect: cardRect(session.display, width, height) });
    return;
  }
  const from = sized ?? { width: innerWidth, height: innerHeight };
  if (from.width === width && from.height === height && sized) return;
  sized = { width, height };
  if (Math.abs(from.width - width) <= 1 || !(barShown() || noteOpen)) {
    await invoke('rec_size', { width, height });
    return;
  }
  const at = await here.innerPosition();
  const scale = devicePixelRatio;
  const rect = { x: Math.round(at.x + ((from.width - width) * scale) / 2), y: at.y, w: Math.round(width * scale), h: Math.round(height * scale) };
  await invoke('rec_window', { label: 'rec-bar', show: true, rect });
}
const refit = () => {
  fitting = fitting.then(fit).catch(() => {});
};
new ResizeObserver(refit).observe(stack);
// Deck Rec placing the window again leaves it at another size than the content's.
addEventListener('resize', () => {
  if (sized && (Math.abs(innerWidth - sized.width) > 1 || Math.abs(innerHeight - sized.height) > 1)) {
    sized = null;
    refit();
  }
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
