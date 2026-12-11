import assert from 'node:assert/strict';
import { createSummaries, commandItem, lineCapacity, lineChars, localSummary, taskItem, visualLines, NEEDED_CHARS, NEEDED_LINES } from '../src/renderer/summaries.mjs';

const stored = new Map();
const storage = { getItem: (key) => stored.get(key) ?? null };
const cache = new Map();
let calls = 0;
let active = 0;
let most = 0;
let changes = 0;
let broken = false;
let tooLong = false;
const lookup = async (items) => items.map(({ text, mode }) => (text.length < 10 || (['needed', 'about:needed'].includes(mode) && text.length < 80) ? null : cache.get(`${mode} ${text}`) ?? false));
const make = async (text, mode) => {
  calls++;
  most = Math.max(most, ++active);
  await new Promise((resolve) => setTimeout(resolve, 5));
  active--;
  if (broken) return { error: 'at the limit' };
  if (tooLong) return { error: 'no result', kind: 'too-long' };
  cache.set(`${mode} ${text}`, `short ${text.at(-1)}`);
  return { text: `short ${text.at(-1)}` };
};
const create = () => createSummaries({ storage, lookup, make, onChange: () => changes++ });
const idle = () => new Promise((resolve) => setTimeout(resolve, 80));
const long = [1, 2, 3, 4, 5].map((n) => `a long enough title ${n}`);

const summaries = create();
// A line item gets no summary, and no request, until the renderer has measured the room for it.
assert.equal(summaries.view('tasks', long[0]), long[0]);
assert.equal(lineCapacity(200, 200, 30), null);
assert.equal(lineCapacity(200, 100, 30), null);
assert.equal(lineCapacity(0, 100, 30), null);
assert.equal(lineCapacity(200, 400, 40), 18);
assert.equal(lineCapacity(200, 400, 40, 0), 20);
assert.equal(lineCapacity(10, 400, 40), 12);
assert.equal(lineCapacity(399, 400, 400), 80);
// Local summaries need no AI: markup, ANSI and fences go, a long path keeps its file name, the first sentence is cut at a word.
assert.equal(localSummary('# **Fixed** the `parser` bug. More text follows.'), 'Fixed the parser bug.');
assert.equal(localSummary('- see [the docs](https://example.com/a) now'), 'see the docs now');
assert.equal(localSummary('\u001b[31mred\u001b[0m   text'), 'red text');
assert.equal(localSummary('```js\nconst a = 1;\n```'), 'const a = 1;');
assert.equal(localSummary('Cannot open C:\\Users\\Guts\\projects\\deck\\summaries.mjs now'), 'Cannot open …/summaries.mjs now');
assert.equal(localSummary('Cannot open /home/guts/projects/deck/src/summaries.mjs now'), 'Cannot open …/summaries.mjs now');
assert.equal(localSummary('See src/app.js now'), 'See src/app.js now');
assert.equal(localSummary('\n\n  Second line wins.  Third. \nnext'), 'Second line wins.');
assert.equal(localSummary('The quick brown fox jumps over the lazy dog', 20), 'The quick brown fox…');
assert.equal(localSummary('The quick brown fox jumps over the lazy dog', 15), 'The quick…');
assert.equal(localSummary('Supercalifragilistic', 8), 'Superca…');
assert.equal(localSummary('Short one', 40), 'Short one');
for (const empty of ['', '   ', null, undefined, '```\n```', '***']) assert.equal(localSummary(empty, 20), '');

// Off by default: nothing is asked, nothing is cached, and a long text is shortened locally at no cost.
assert.equal(summaries.enabled(), true);
assert.equal(summaries.ai(), false);
assert.equal(summaries.view('tasks', long[0], 20), 'a long enough title…');
assert.equal(summaries.view('tasks', long[0]), long[0]);
assert.equal(summaries.view('descriptions', long[0], 20), long[0]);
assert.equal(summaries.mode('tasks'), 'line');
assert.equal(summaries.mode('results'), 'needed');
const wordy = 'word '.repeat(80);
assert.ok(summaries.view('results', wordy).endsWith('…') && summaries.view('results', wordy).length <= NEEDED_CHARS);
assert.equal(summaries.view('results', 'a short result'), 'a short result');
assert.equal(summaries.view('failures', 'a short reason', true), 'a short reason');
assert.equal(await summaries.pending([['tasks', long[0]], ['tabs', long[0]], ['tabs', 'short']]), 1);
await idle();
assert.equal(calls, 0);
assert.equal(cache.size, 0);

stored.set('summaries.ai', 'true');
summaries.reset();
for (const text of [...long, 'short']) assert.equal(summaries.view('tasks', text, 20), text);
await idle();
assert.equal(calls, 5);
assert.equal(most, 2);
assert.ok([...cache.keys()].every((key) => key.startsWith('line:20 ')));
assert.equal(summaries.view('tasks', long[0], 20), 'short 1');
assert.equal(summaries.view('tasks', 'short', 20), 'short');
assert.ok(changes > 0);

// Another capacity is another request; the same capacity reuses the cache.
assert.equal(summaries.view('tasks', long[0]), long[0]);
assert.equal(summaries.view('tasks', long[0], 14), long[0]);
await idle();
assert.equal(calls, 6);
assert.ok(cache.has(`line:14 ${long[0]}`));
assert.equal(summaries.view('tasks', long[0], 14), 'short 1');
assert.equal(summaries.view('tasks', long[0], 20), 'short 1');
calls = 5;

// Off restores the originals at once; on again reuses the summaries, also after a restart.
stored.set('summaries', 'false');
summaries.reset();
assert.equal(summaries.view('tasks', long[0], 20), long[0]);
stored.set('summaries', 'true');
assert.equal(summaries.view('tasks', long[0], 20), 'short 1');
const restarted = create();
restarted.view('tasks', long[1], 20);
await idle();
assert.equal(restarted.view('tasks', long[1], 20), 'short 2');
assert.equal(calls, 5);

stored.set('summary.tasks', 'off');
assert.equal(summaries.view('tasks', long[0], 20), long[0]);

// Repeated failures stop the queue and keep the originals.
broken = true;
calls = 0;
for (const text of long) summaries.view('commands', `${text} again`, 20);
await idle();
assert.ok(calls >= 3 && calls <= 4, String(calls));
assert.equal(summaries.view('commands', `${long[0]} again`, 20), `${long[0]} again`);

// A reply over the length limit is no failure: the original stays and the queue keeps going.
broken = false;
summaries.reset();
tooLong = true;
calls = 0;
const overs = long.map((text) => `${text} over`);
for (const text of overs) summaries.view('commands', text, 20);
await idle();
assert.equal(calls, 5);
for (const text of overs) assert.equal(summaries.view('commands', text, 20), text);
tooLong = false;
summaries.view('commands', `${long[0]} fine`, 20);
await idle();
assert.equal(calls, 6);
assert.equal(summaries.view('commands', `${long[0]} fine`, 20), 'short e');

// A 'needed' text is asked as needed:wrapped only once its block was measured wrapping past NEEDED_LINES.
assert.equal(visualLines(100, 20), 5);
assert.equal(visualLines(0, 20), 0);
assert.ok(visualLines(100, 20) > NEEDED_LINES && visualLines(80, 20) <= NEEDED_LINES);
const reason = 'exit 1: a long single line of error that wraps in a narrow card';
cache.clear();
calls = 0;
assert.equal(summaries.view('failures', reason), reason);
assert.equal(summaries.view('failures', reason, false), reason);
await idle();
assert.equal(calls, 0);
assert.equal(summaries.view('failures', reason, true), reason);
await idle();
assert.equal(calls, 1);
assert.ok(cache.has(`needed:wrapped ${reason}`));
assert.equal(summaries.view('failures', reason, true), `short ${reason.at(-1)}`);

assert.equal(commandItem({ shell: 'Monitor', background: true }), 'monitors');
assert.equal(commandItem({ shell: 'Bash', background: true }), 'commands');
assert.equal(commandItem({ shell: 'Agent', background: true }), 'tasks');
assert.equal(taskItem({ kind: 'run' }, false), 'commands');
assert.equal(commandItem({ shell: 'Bash' }), 'commands');
assert.equal(taskItem({}, true), 'delegates');
assert.equal(taskItem({}, false), 'tasks');
// Descriptions are off by default and are asked as about:N, or as about:needed for a complex item only.
assert.equal(summaries.mode('descriptions'), 'off');
assert.equal(summaries.view('descriptions', long[2], 20), long[2]);
stored.set('summary.descriptions', 'wrapped');
assert.equal(summaries.mode('descriptions'), 'off');
stored.set('summary.descriptions', 'line');
assert.equal(summaries.mode('descriptions'), 'line');
assert.ok(summaries.oneLine('descriptions'));
calls = 0;
assert.equal(summaries.view('descriptions', long[2], 24), long[2]);
await idle();
assert.equal(calls, 1);
assert.ok(cache.has(`about:24 ${long[2]}`));
assert.equal(summaries.view('descriptions', long[2], 24), 'short 3');
assert.equal(await summaries.pending([['descriptions', long[3]], ['descriptions', 'short']]), 1);
stored.set('summary.descriptions', 'needed');
assert.equal(summaries.mode('descriptions'), 'needed');
assert.equal(summaries.oneLine('descriptions'), false);
const complex = `${long[4]} that runs the whole suite, then a build, then the release checks`;
calls = 0;
assert.equal(summaries.view('descriptions', long[4], 24), long[4]);
assert.equal(summaries.view('descriptions', complex, true), complex);
await idle();
assert.equal(calls, 1);
assert.ok(cache.has(`about:needed ${complex}`));
assert.equal(summaries.view('descriptions', complex), `short ${complex.at(-1)}`);
assert.equal(await summaries.pending([['descriptions', complex], ['descriptions', long[3]]]), 0);
stored.delete('summary.descriptions');

// A line item not drawn yet takes the room last measured for its kind of row; a description is asked whatever its length.
assert.equal(lineChars('tasks', 'a'.repeat(40), null), null);
assert.equal(lineChars('tasks', 'a'.repeat(30), 28), null);
assert.equal(lineChars('tasks', 'a'.repeat(31), 28), 28);
assert.equal(lineChars('descriptions', 'npm test', 28), 28);
assert.equal(lineChars('descriptions', '', 28), null);

// prefetch queues a whole set at once, so the progress shows its real total from the first tick; cached ones are not asked again.
cache.set('line:20 a cached title text', 'cached');
const batchTicks = [];
const batch = createSummaries({ storage, lookup, make, onProgress: () => batchTicks.push(batch.progress()) });
calls = 0;
batch.prefetch([
  ['commands', 'prefetched title number 1', 20], ['commands', 'prefetched title number 2', 20], ['monitors', 'a cached title text', 20],
  ['results', 'r'.repeat(90)], ['failures', 'a short reason'], ['descriptions', 'off by default'],
]);
await idle();
assert.deepEqual(batchTicks[0], { done: 0, total: 3, active: true });
assert.equal(calls, 3);
assert.equal(batch.view('monitors', 'a cached title text', 20), 'cached');
batch.prefetch([['commands', 'prefetched title number 1', 20], ['results', 'r'.repeat(90)]]);
await idle();
assert.equal(calls, 3);
// progress() counts the queue: done of total while it has work, nothing once it is empty, and not active when it cannot run.
const ticks = [];
const counted = createSummaries({ storage, lookup, make, onProgress: () => ticks.push(counted.progress()) });
assert.deepEqual(counted.progress(), { done: 0, total: 0, active: false });
for (const n of [1, 2, 3, 4]) counted.view('tabs', `progress text number ${n}`, 20);
await idle();
assert.ok(ticks.some((p) => p.active && p.total === 4 && p.done === 0));
assert.ok(ticks.some((p) => p.active && p.total === 4 && p.done === 2));
assert.deepEqual(counted.progress(), { done: 0, total: 0, active: false });
stored.set('summaries', 'false');
counted.reset();
assert.equal(counted.progress().active, false);
stored.set('summaries', 'true');
console.log('summaries ok');
