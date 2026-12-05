import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { loadLocale } from '../src/renderer/i18n.mjs';

globalThis.window = {};
globalThis.fetch = async (url) => ({ ok: true, json: async () => JSON.parse(readFileSync(url, 'utf8')) });
const { spaceText } = await import('../src/renderer/rec-live.mjs');
await loadLocale('en');
assert.equal(spaceText(42e9, 10800, 1080), '42 GB free · ~3h at 1080p');
assert.equal(spaceText(500e6, 1200, 720), '500 MB free · ~20m at 720p');
assert.equal(spaceText(42e9, null, 1080), '42 GB free');
await loadLocale('es-PE');
assert.equal(spaceText(42e9, null, 1080), '42 GB libres');

const rec = readFileSync(new URL('../src/renderer/rec.mjs', import.meta.url), 'utf8');
const html = readFileSync(new URL('../src/renderer/rec.html', import.meta.url), 'utf8');
const section = (start, end) => {
  const from = rec.indexOf(start);
  const to = rec.indexOf(end, from);
  assert.ok(from >= 0 && to > from);
  return rec.slice(from, to);
};
const defaults = section('const DEFAULTS', 'function stored');
const fields = section('const FIELDS', 'document.addEventListener');
const options = section('function recordOptions', 'export async function startRecording');
const { initial, changed } = runInNewContext(`
  ${defaults}
  const s = { ...DEFAULTS };
  ${fields}
  ${options}
  const initial = recordOptions();
  for (const id of ['noise', 'gate', 'tracks']) setField({ id, type: 'checkbox', checked: true });
  ({ initial, changed: recordOptions() });
`);
for (const id of ['noise', 'gate', 'tracks']) {
  assert.equal(initial[id], false);
  assert.equal(changed[id], true);
  assert.ok(html.includes(`id="${id}" class="switch" type="checkbox"`));
}

const load = section('function stored', 'const save =').replace('export ', '');
const loadTracks = (value) => runInNewContext(`${defaults}${load} settings.tracks;`, {
  localStorage: { getItem: (key) => (key === 'deckRec' ? JSON.stringify(value) : null) },
});
assert.equal(loadTracks({ tracks: true }), false);
assert.equal(loadTracks({ tracks: true, gate: false }), true);

const requests = [];
const footer = {};
const state = { kind: 'monitor', monitor: 0, fps: 30, height: 1080 };
const refresh = runInNewContext(`
  let spaceRequest;
  let folder = 'old folder';
  ${section('async function refreshSpace', 'function drawFolder')}
  ({ refreshSpace, setFolder: (value) => { folder = value; } });
`, {
  s: state,
  sources: { monitors: [{ width: 1920, height: 1080 }] },
  shotSize: null,
  cameraSize: (monitor) => monitor,
  recordOptions: () => state,
  $: () => footer,
  t: (key) => key,
  spaceText: (bytes, seconds, height) => [bytes, seconds, height],
  invoke: (command, args) => new Promise((resolve) => requests.push({ command, ...args, resolve })),
});
const first = refresh.refreshSpace();
state.fps = 60;
state.height = 720;
const second = refresh.refreshSpace();
refresh.setFolder('new folder');
const third = refresh.refreshSpace();
assert.equal(requests.length, 3);
assert.deepEqual(requests.map(({ command, options }) => [command, options.fps, options.height, options.width]), [
  ['recorder_space', 30, 1080, 1920], ['recorder_space', 60, 720, 1920], ['recorder_space', 60, 720, 1920],
]);
requests[2].resolve({ bytes: 50e9, seconds: 2400 });
await third;
requests[1].resolve({ bytes: 42e9, seconds: 2100 });
requests[0].resolve({ bytes: 42e9, seconds: 4500 });
await Promise.all([first, second]);
assert.deepEqual(footer.textContent, [50e9, 2400, 720]);
console.log('recorder check ok');
