import assert from 'node:assert/strict';
import { createSummaries, commandItem, taskItem } from '../src/renderer/summaries.mjs';

const stored = new Map();
const storage = { getItem: (key) => stored.get(key) ?? null };
const cache = new Map();
let calls = 0;
let active = 0;
let most = 0;
let changes = 0;
let broken = false;
const lookup = async (items) => items.map(({ text, mode }) => (text.length < 10 ? null : cache.get(`${mode} ${text}`) ?? false));
const make = async (text, mode) => {
  calls++;
  most = Math.max(most, ++active);
  await new Promise((resolve) => setTimeout(resolve, 5));
  active--;
  if (broken) return { error: 'at the limit' };
  cache.set(`${mode} ${text}`, `short ${text.at(-1)}`);
  return { text: `short ${text.at(-1)}` };
};
const create = () => createSummaries({ storage, lookup, make, onChange: () => changes++ });
const idle = () => new Promise((resolve) => setTimeout(resolve, 80));
const long = [1, 2, 3, 4, 5].map((n) => `a long enough title ${n}`);

const summaries = create();
// Off by default: nothing is asked and nothing changes.
assert.equal(summaries.view('tasks', long[0]), long[0]);
assert.equal(summaries.mode('tasks'), 'line');
assert.equal(summaries.mode('results'), 'needed');
assert.equal(await summaries.pending([['tasks', long[0]], ['tabs', long[0]], ['tabs', 'short']]), 1);
await idle();
assert.equal(calls, 0);

stored.set('summaries', 'true');
for (const text of [...long, 'short']) assert.equal(summaries.view('tasks', text), text);
await idle();
assert.equal(calls, 5);
assert.equal(most, 2);
assert.equal(summaries.view('tasks', long[0]), 'short 1');
assert.equal(summaries.view('tasks', 'short'), 'short');
assert.ok(changes > 0);

// Off restores the originals at once; on again reuses the summaries, also after a restart.
stored.set('summaries', 'false');
summaries.reset();
assert.equal(summaries.view('tasks', long[0]), long[0]);
stored.set('summaries', 'true');
assert.equal(summaries.view('tasks', long[0]), 'short 1');
const restarted = create();
restarted.view('tasks', long[1]);
await idle();
assert.equal(restarted.view('tasks', long[1]), 'short 2');
assert.equal(calls, 5);

stored.set('summary.tasks', 'off');
assert.equal(summaries.view('tasks', long[0]), long[0]);

// Repeated failures stop the queue and keep the originals.
broken = true;
calls = 0;
for (const text of long) summaries.view('commands', `${text} again`);
await idle();
assert.ok(calls >= 3 && calls <= 4, String(calls));
assert.equal(summaries.view('commands', `${long[0]} again`), `${long[0]} again`);

assert.equal(commandItem({ shell: 'Monitor', background: true }), 'monitors');
assert.equal(commandItem({ shell: 'Bash', background: true }), 'commands');
assert.equal(commandItem({ shell: 'Agent', background: true }), 'tasks');
assert.equal(taskItem({ kind: 'run' }, false), 'commands');
assert.equal(commandItem({ shell: 'Bash' }), 'commands');
assert.equal(taskItem({}, true), 'delegates');
assert.equal(taskItem({}, false), 'tasks');
console.log('summaries ok');
