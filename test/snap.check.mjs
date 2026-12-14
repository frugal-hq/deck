import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8').replaceAll('\r\n', '\n');
const snap = read('src/renderer/snap.mjs');
const html = read('src/renderer/snap.html');
const editorSource = read('src/renderer/snap-editor.mjs');
const app = read('src/renderer/app.js');
const section = (source, start, end) => {
  const from = source.indexOf(start);
  const to = source.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return source.slice(from, to);
};
// Values made in the vm have its prototypes: compare them as plain data.
const plain = (value) => JSON.parse(JSON.stringify(value));

const pure = runInNewContext(`
  ${section(snap, '// Pure:', '// Page:')}
  ({ options, selection, windowAt, clip, editorSize, bytesText, ago, hex, beside, LAUNCHER });
`, { Intl });

const defaults = { mode: 'region', delay: 0, cursor: false, after: 'editor', monitor: 0 };
assert.deepEqual(plain(pure.options(null)), defaults);
assert.deepEqual(plain(pure.options({ mode: 'x', delay: '5', cursor: 'yes', after: 1, monitor: -1 })), defaults);
const saved = { mode: 'window', delay: 5, cursor: true, after: 'send', monitor: 2 };
assert.deepEqual(plain(pure.options(saved)), saved);

// Either drag direction, whole pixels, inside the image.
assert.deepEqual(plain(pure.selection({ x: 50.5, y: 40 }, { x: -3, y: 10.2 }, 100, 30)), { x: 0, y: 10, w: 51, h: 20 });
const windows = [{ hwnd: 1, x: 0, y: 0, w: 10, h: 10 }, { hwnd: 2, x: 0, y: 0, w: 100, h: 100 }];
assert.equal(pure.windowAt(windows, 5, 5).hwnd, 1);
assert.equal(pure.windowAt(windows, 10, 5).hwnd, 2);
assert.equal(pure.windowAt(windows, 100, 5), null);
assert.deepEqual(plain(pure.clip({ x: -8, y: 5, w: 20, h: 200 }, 100, 50)), { x: 0, y: 5, w: 12, h: 45 });
assert.equal(pure.clip({ x: 100, y: 0, w: 5, h: 5 }, 100, 50), null);

const work = { width: 1920, height: 1040 };
assert.deepEqual(plain(pure.editorSize(10, 10, 1, work)), { width: 760, height: 520 });
assert.deepEqual(plain(pure.editorSize(5000, 4000, 1, work)), { width: 1872, height: 992 });
assert.deepEqual(plain(pure.editorSize(2000, 1000, 2, work)), { width: 1064, height: 767 });

assert.equal(pure.bytesText(2500, 'en'), '3 kB');
assert.equal(pure.bytesText(1_500_000, 'en'), '1.5 MB');
assert.equal(pure.ago(59_999, 'en', 'just now'), 'just now');
assert.equal(pure.ago(120_000, 'en', 'just now'), '2 minutes ago');
assert.equal(pure.ago(7_200_000, 'en', 'just now'), '2 hours ago');
assert.equal(pure.hex(0, 10, 255), '#000AFF');
assert.deepEqual(plain(pure.beside(10, 10, 800, 600)), { left: 28, top: 28 });
assert.deepEqual(plain(pure.beside(790, 590, 800, 600)), { left: 656, top: 430 });

// The page has every element the script asks for.
const ids = new Set([...html.matchAll(/\sid="([^"]+)"/g)].map(([, id]) => id));
for (const [, id] of `${snap}\n${editorSource}`.matchAll(/\$\('([\w-]+)'\)/g)) assert.ok(ids.has(id), `#${id} in snap.html`);
assert.match(html, /<canvas id="snap-canvas"/);
assert.match(snap, /navigator\.clipboard\.write\(\[new ClipboardItem\(\{ 'image\/png':/);
assert.doesNotMatch(html, /\stitle="/);

// Every command both windows call is registered, with argument names its Rust function takes.
const registered = read('src-tauri/src/main.rs');
const rust = read('src-tauri/src/snap.rs');
const signature = (command) => {
  const found = rust.match(new RegExp(`pub (?:async )?fn ${command}\\(([^)]*)\\)`));
  assert.ok(found, command);
  return [...found[1].matchAll(/(\w+): (?!AppHandle|WebviewWindow)/g)].map(([, name]) => name);
};
const calls = [...`${snap}\n${app}`.matchAll(/(?:invoke|callSnap)\('(snap_\w+)'(?:, (\{[^()]*?\}|args))?\)/g)];
for (const [, command, args = ''] of calls) {
  assert.ok(registered.includes(`snap::${command},`), `${command} registered`);
  const names = signature(command);
  const sent = args === 'args' ? ['rect', 'size'] : [...args.matchAll(/[{,]\s*(\w+)(?=\s*[:,}])/g)].map(([, name]) => name);
  for (const name of sent.slice(0, args.startsWith('{ options') ? 1 : sent.length)) assert.ok(names.includes(name), `${command}: ${name}`);
}
assert.deepEqual([...new Set(calls.map(([, command]) => command))].sort(), [
  'snap_capture', 'snap_folder', 'snap_hotkey', 'snap_ocr', 'snap_open', 'snap_reveal', 'snap_save', 'snap_set_folder', 'snap_view', 'snap_windows',
]);
assert.match(read('src-tauri/capabilities/default.json'), /"snap"\]/);

// Send to chat: Deck Snap asks the main window, which pastes into the open chat and answers.
assert.match(snap, /emitTo\('main', 'snap-send'/);
assert.match(app, /listen\('snap-send'.*emitTo\('snap', 'snap-sent', sendSnap\(payload\)\)/);
const pasted = [];
const chat = { state: 'running', cwd: 'C:\\fake\\my-project', term: { paste: (text) => pasted.push(text), focus() {} } };
const chats = new Map();
const sendSnap = runInNewContext(`${section(app, 'function sendSnap', "window.__TAURI__.event.listen('snap-send'")} sendSnap;`, {
  chats,
  activeId: 'a',
  settingsDialog: { open: false },
  t: (key) => key,
  attach: (_, files) => pasted.push(...files),
  backToTerminal: () => {},
  folderName: (cwd) => cwd.split('\\').pop(),
});
assert.deepEqual(plain(sendSnap({ text: 'read' })), { error: 'snap.no-chat' });
chats.set('a', chat);
assert.deepEqual(plain(sendSnap({ path: 'C:\\fake\\snap-1.png' })), { folder: 'my-project' });
assert.deepEqual(plain(sendSnap({ text: 'two\nlines' })), { folder: 'my-project' });
assert.deepEqual(plain(sendSnap({})), { error: 'snap.send.failed' });
assert.deepEqual(pasted, ['C:\\fake\\snap-1.png', 'two\nlines']);

// ---------- Annotation editor: shape model, history, crop ----------
const ed = await import('../src/renderer/snap-editor.mjs');
const style = { color: '#e5383b', size: 'm', unit: 2 };
const measure = (text, font) => (text.length * font) / 2;
const p = (x, y) => ({ x, y });
const make = (type, id, from, to) => ed.drawTo(ed.createShape(type, id, from, style), from, to);

const arrow = make('arrow', 1, p(0, 0), p(100, 0));
const rect = make('rect', 2, p(80, 60), p(20, 20));
assert.equal(arrow.width, 8);
assert.deepEqual([rect.x, rect.y, rect.w, rect.h], [20, 20, 60, 40]);
assert.equal(ed.isEmpty(arrow), false);
assert.equal(ed.isEmpty(ed.createShape('pen', 3, p(1, 1), style)), true);
assert.equal(ed.isEmpty(make('blur', 3, p(1, 1), p(2, 50))), true);
assert.equal(ed.isEmpty(ed.createShape('text', 3, p(1, 1), style)), true);
assert.deepEqual(ed.moveShape(arrow, 5, 6).b, p(105, 6));
assert.deepEqual(ed.moveShape(make('marker', 4, p(0, 0), p(4, 4)), 1, 2).points, [p(1, 2), p(5, 6)]);
assert.equal(ed.moveShape(rect, -20, 0).x, 0);
assert.deepEqual(arrow.a, p(0, 0), 'shapes are not changed in place');

const bigger = ed.restyle({ ...ed.createShape('text', 5, p(10, 50), style), text: 'abcd' }, { size: 'l' });
assert.deepEqual([bigger.width, bigger.font], [14, 38]);
assert.equal(ed.restyle(arrow, { color: arrow.color }), arrow);
const pixel = make('pixel', 6, p(200, 200), p(260, 240));
assert.equal(ed.restyle(pixel, { color: '#000000' }), pixel);

// Outlines are hit on the stroke, redactions anywhere inside, the topmost first.
const shapes = [arrow, rect, pixel];
assert.equal(ed.hitTest(shapes, p(50, 3), 2, measure), arrow);
assert.equal(ed.hitTest(shapes, p(20, 40), 2, measure), rect);
assert.equal(ed.hitTest(shapes, p(50, 40), 2, measure), null);
assert.equal(ed.hitTest(shapes, p(230, 220), 2, measure), pixel);
assert.equal(ed.hitTest([pixel, { ...pixel, id: 7 }], p(230, 220), 2, measure).id, 7);
assert.deepEqual(ed.boundsOf(arrow, measure), { x: -4, y: -4, w: 108, h: 8 });

// Undo and redo walk the snapshots; a new change drops what was undone.
let history = ed.createHistory();
history = ed.commit(history, ed.addShape(history.present, arrow));
history = ed.commit(history, ed.addShape(history.present, rect));
assert.equal(ed.commit(history, history.present), history);
assert.equal(ed.removeShape(history.present, 99), history.present);
history = ed.undo(history);
assert.deepEqual(history.present.shapes, [arrow]);
history = ed.redo(history);
assert.deepEqual(history.present.shapes, [arrow, rect]);
history = ed.commit(history, ed.removeShape(history.present, 1));
assert.deepEqual(history.present.shapes, [rect]);
history = ed.undo(ed.undo(ed.undo(history)));
assert.equal(history.present, ed.EMPTY);
assert.equal(ed.undo(history), history);
history = ed.commit(history, ed.addShape(history.present, pixel));
assert.equal(ed.redo(history), history);
assert.deepEqual(ed.replaceShape(history.present, { ...pixel, x: 1 }).shapes.map((s) => s.x), [1]);

// Crop: whole pixels inside what shows now, and pointer positions map through it.
const full = ed.visibleArea(ed.EMPTY, 960, 540);
assert.deepEqual(full, { x: 0, y: 0, w: 960, h: 540 });
const kept = ed.cropTo(p(700.5, 400.2), p(100.7, 100), full);
assert.deepEqual(kept, { x: 100, y: 100, w: 601, h: 301 });
assert.equal(ed.visibleArea({ shapes: [], crop: kept }, 960, 540), kept);
assert.deepEqual(ed.cropTo(p(0, 0), p(2000, 2000), kept), kept);
assert.equal(ed.cropTo(p(10, 10), p(14, 200), full), null);
assert.equal(ed.cropTo(p(0, 0), p(50, 50), kept), null);
assert.deepEqual(ed.toImage(50, 25, 100, 100, kept), p(400.5, 175.25));
assert.deepEqual(ed.toImage(-5, 500, 100, 100, kept), p(100, 401));

assert.equal(ed.layoutOf('c'), 'c');
assert.equal(ed.layoutOf(null), 'a');
const base = { width: 760, height: 520 };
assert.deepEqual(ed.layoutSize(base, 'a', work), base);
assert.equal(ed.layoutSize(base, 'b', work).width, 1112);
assert.equal(ed.layoutSize(base, 'c', work).width, 1120);
assert.equal(ed.layoutSize({ width: 1872, height: 992 }, 'b', work).width, 1872);
assert.doesNotMatch(editorSource, /\.title\s*=/);

// The Snap hotkey is editable: its combo is sent to Rust at each start and on each change, and the rows and tip follow it.
assert.match(app, /SHORTCUTS = \{[^}]*snap: 'Alt\+Shift\+S'/);
assert.match(app, /callSnap\('snap_hotkey', \{ on, combo \}\)/);
assert.match(rust, /pub async fn snap_hotkey\(app: AppHandle, on: bool, combo: Option<String>\)/);
assert.match(read('src/renderer/index.html'), /data-row="snap"[\s\S]*data-reset="snap"[\s\S]*data-edit="snap"/);
assert.match(read('src/renderer/index.html'), /id="screenshot"[^>]*data-kbd="snap"/);
// Each tool's button next to the chat has its own switch, on until turned off.
assert.match(app, /\$\('screenshot'\)\.hidden = !\(on && toolBarOn\('snap'\)\)/);
assert.match(app, /button\.hidden = !\(recorderOn\(\) && toolBarOn\('recorder'\)\) && !on/);

console.log('snap check ok');
