import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8').replaceAll('\r\n', '\n');
const snap = read('src/renderer/snap.mjs');
const html = read('src/renderer/snap.html');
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
for (const [, id] of snap.matchAll(/\$\('([\w-]+)'\)/g)) assert.ok(ids.has(id), `#${id} in snap.html`);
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

console.log('snap check ok');
