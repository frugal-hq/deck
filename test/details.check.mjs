// The chat details card and its rows, run from app.js on a minimal DOM.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createSummaries, lineCapacity, lineRoom, visualLines, LINE_MIN, NEEDED_LINES, taskItem, commandItem } from '../src/renderer/summaries.mjs';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8').replaceAll('\r', '');
const app = read('../src/renderer/app.js');
const lineChars = Number(read('../src-tauri/src/summary.rs').match(/LINE_CHARS: usize = (\d+)/)[1]);
const source = (pattern) => {
  const found = app.match(pattern);
  assert.ok(found, `app.js lost ${pattern}`);
  return found[0];
};
const fn = (name) => source(new RegExp(`^function ${name}\\([^\\n]*\\{\\n[\\s\\S]*?^}`, 'm'));
const line = (name) => source(new RegExp(`^const ${name} = .*$`, 'm'));

let wrapHeight = 20; // The drawn height of a block; the line height is 20.
class Element {
  constructor(tag) {
    Object.assign(this, { tag, className: '', dataset: {}, attributes: {}, childNodes: [], parentNode: null, scrollTop: 0 });
    const names = () => this.className.split(' ').filter(Boolean);
    this.classList = {
      contains: (name) => names().includes(name),
      add: (name) => this.classList.toggle(name, true),
      toggle: (name, on) => { this.className = [...names().filter((entry) => entry !== name), ...(on ? [name] : [])].join(' '); },
    };
  }
  // A box 200px wide unless set, and 8px a character.
  get clientWidth() { return this.width ?? 200; }
  get isConnected() { return true; }
  getBoundingClientRect() { return { height: wrapHeight }; }
  get scrollWidth() { return this.textContent.length * 8; }
  get textContent() { return this.childNodes.map((child) => child.textContent).join(''); }
  set textContent(value) { this.replaceChildren(String(value)); }
  get childElementCount() { return this.childNodes.filter((child) => child.tag !== '#text').length; }
  get previousSibling() { return this.parentNode.childNodes[this.parentNode.childNodes.indexOf(this) - 1] ?? null; }
  get outerHTML() {
    if (this.tag === '#text') return this.textContent;
    return `<${this.tag} ${this.className} ${JSON.stringify([this.dataset, this.attributes])}>${this.childNodes.map((child) => child.outerHTML).join('')}</${this.tag}>`;
  }
  remove() {
    if (this.parentNode) this.parentNode.childNodes.splice(this.parentNode.childNodes.indexOf(this), 1);
    this.parentNode = null;
  }
  insertBefore(child, before) {
    child.remove();
    child.parentNode = this;
    this.childNodes.splice(before ? this.childNodes.indexOf(before) : this.childNodes.length, 0, child);
  }
  append(...children) {
    for (const child of children) this.insertBefore(typeof child === 'string' ? text(child) : child, null);
  }
  replaceChildren(...children) {
    for (const child of [...this.childNodes]) child.remove();
    this.append(...children);
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  matches(selector) {
    if (selector.startsWith('.')) return this.classList.contains(selector.slice(1));
    if (selector === '[data-card]') return 'card' in this.dataset;
    if (selector === '[data-wrap]') return 'wrap' in this.dataset;
    return this.tag === selector;
  }
  querySelectorAll(selector) {
    return this.childNodes.filter((child) => child.tag !== '#text')
      .flatMap((child) => [...(child.matches(selector) ? [child] : []), ...child.querySelectorAll(selector)]);
  }
  querySelector(selector) {
    if (selector.startsWith(':scope > ')) return this.childNodes.find((child) => child.tag !== '#text' && child.matches(selector.slice(9))) ?? null;
    return this.querySelectorAll(selector)[0] ?? null;
  }
}
class Text extends Element {
  constructor(value) { super('#text'); this.value = value; }
  get textContent() { return this.value; }
  matches() { return false; }
}
function text(value) { return new Text(value); }

const stored = new Map([['summaries', 'true'], ['summaries.ai', 'true'], ['summary.tasks', 'line']]);
const asked = [];
const modes = [];
let broken = false;
const errors = [];
const summaries = createSummaries({
  storage: { getItem: (key) => stored.get(key) ?? null },
  lookup: async (items) => items.map(({ text, mode }) => (mode.startsWith('line') && text.length <= Number(mode.split(':')[1] ?? lineChars) ? null : text.length <= 280 && mode === 'needed' ? null : false)),
  make: async (text, mode) => {
    asked.push(text);
    modes.push(mode);
    return broken ? { error: 'Not logged in' } : { text: `short ${text.slice(0, 6)}` };
  },
  onError: (error) => errors.push(error),
});

const card = new Element('div');
const made = []; // The elements drawn since the last scenario; fitTitles measures these.
const stubs = {
  document: { createElement: (tag) => (made[made.push(new Element(tag)) - 1]), querySelectorAll: () => made.filter((element) => element.dataset.fit !== undefined) },
  setTimeout: () => 1, lineCapacity, lineRoom, visualLines, LINE_MIN, NEEDED_LINES, card, placeCard: () => {},
  getComputedStyle: () => ({ lineHeight: '20px', fontSize: '14px' }), summaries, taskItem, commandItem,
  t: (key) => key, tp: (key) => key,
  statusMark: () => new Element('i'), icon: () => new Element('i'), typeChip: (type, label) => text(label),
  taskCauseChip: () => null, accountLabel: (id) => id, taskSpan: () => '', infoTime: () => '', copyFromCard: () => () => {},
  closeCard: () => {}, prefetchSummaries: () => {}, cardButton: () => new Element('button'),
  compact: { format: String }, currentIndex: null, TASK_STATUS: {}, shownInFull: new Set(),
};
const code = [
  ...['isLocal', 'taskAccount', 'fitKey', 'rooms', 'quietAbout', 'wrapped', 'fitted', 'titled', 'commandTitle', 'activityTitle', 'activityAbout', 'isFailed', 'checkFailed', 'taskStatus', 'timedOut', 'stateLabel'].map(line),
  ...['node', 'taskState', 'summaryTitle', 'fitTitles', 'originalButton', 'originalLink', 'summaryBlock', 'cardBlock', 'drawCard', 'patchChildren', 'whyFailed', 'actRow', 'taskRow'].map(fn),
  'let cardRow = null; let cardPinned = true; let fitTimer = 0;',
  'return { fitTitles, taskRow, open: (row) => { cardRow = row; drawCard(); }, refresh: (row) => { cardRow.card = row.card; drawCard(); } };',
].join('\n');
const { fitTitles, taskRow, open, refresh } = new Function(...Object.keys(stubs), code)(...Object.values(stubs));
const idle = () => new Promise((resolve) => setTimeout(resolve, 20));
const why = () => card.querySelector('.card__why')?.textContent;
const heading = () => card.querySelector('.card__title');

// The reason box shows for every way a task ends badly, and a refresh keeps it.
const ends = [
  [{ status: 'failed', result: 'timed out' }, 'task.why-failed\ntimed out'],
  [{ status: 'failed', kind: 'edit', cause: 'brief', result: 'same failure twice' }, 'task.why-check-failed\nsame failure twice'],
  [{ status: 'failed', failures: [{ reason: 'boom', account: 'a', exit: 1 }] }, 'task.why-failed\n- task.failure-detail'],
  [{ status: 'failed' }, 'task.no-end'],
  [{ status: 'cancelled', result: 'stopped by you' }, 'task.why-stopped\nstopped by you'],
];
for (const [index, [task, expected]] of ends.entries()) {
  const make = () => taskRow({ key: `chat:job-${index}`, name: 'job', description: 'job', ...task }, true);
  const row = make();
  open(row);
  assert.ok(why()?.includes(expected), `${index}: ${why()}`);
  refresh(make());
  assert.ok(why()?.includes(expected), `${index} after a refresh: ${why()}`);
}

// A long reason shows its summary with a link to the original.
const reason = 'the check did not pass '.repeat(20);
const failed = () => taskRow({ key: 'chat:long', name: 'job', description: 'job', status: 'failed', result: reason }, true);
open(failed());
await idle();
refresh(failed());
assert.ok(why().includes('short the ch') && why().includes('summary.show-original'), why());

// A reason under the size rule that wraps past NEEDED_LINES where it is drawn is summarized too.
const wrapping = 'check failed: exit 1 '.repeat(8).trim();
const wraps = () => taskRow({ key: 'chat:wrap', name: 'job', description: 'job', status: 'failed', failures: [{ reason: wrapping, account: 'a', exit: 1 }] }, true);
asked.length = 0;
open(wraps());
fitTitles();
await idle();
assert.deepEqual(asked, []);
wrapHeight = 20 * (NEEDED_LINES + 1);
fitTitles();
await idle();
assert.deepEqual(asked, [wrapping]);
refresh(wraps());
assert.ok(why().includes('summary.show-original'), why());
wrapHeight = 20;

// A long title in a One line kind is queued and replaced in the list and the card; only the card's tip keeps the original.
const title = 'Kuraka: fix 2 bugs in System > Updates Stalwart card, no commit';
for (const [item, extra] of [['tasks', { key: 'chat:agent-1.jsonl' }], ['delegates', { key: 'chat:d', kind: 'edit' }], ['commands', { key: 'chat:r', kind: 'run' }]]) {
  asked.length = 0;
  made.length = 0;
  const make = () => taskRow({ name: item, description: `${item} ${title}`, status: 'done', ...extra }, true);
  assert.equal(taskItem(extra, item === 'delegates'), item);
  const row = make();
  open(row);
  assert.ok(heading().classList.contains('is-line'));
  assert.equal(heading().dataset.tip, `${item} ${title}`);
  // Nothing is asked until a title is measured; then only the overflowing ones, at the characters that fit.
  await idle();
  assert.deepEqual(asked, []);
  fitTitles();
  await idle();
  assert.deepEqual(asked, [`${item} ${title}`]);
  const next = make();
  refresh(next);
  for (const shown of [next.querySelector('.act__t'), heading()]) {
    assert.equal(shown.textContent, `short ${`${item} ${title}`.slice(0, 6)}`);
  }
  assert.equal(next.querySelector('.act__t').dataset.tip, undefined);
  assert.equal(heading().dataset.tip, `${item} ${title}`);
}

// With Summaries off, or the kind set to off, the card title still carries the whole one in its tip; the row has none.
for (const [name, key, value] of [['disabled', 'summaries', 'false'], ['kind off', 'summary.delegates', 'off']]) {
  const before = stored.get(key);
  stored.set(key, value);
  const row = taskRow({ key: `chat:${name}`, name, description: `${name} ${title}`, status: 'done', kind: 'edit' }, true);
  open(row);
  for (const shown of [row.querySelector('.act__t'), heading()]) {
    assert.equal(shown.textContent, `${name} ${title}`);
  }
  assert.equal(row.querySelector('.act__t').dataset.tip, undefined);
  assert.equal(heading().dataset.tip, `${name} ${title}`);
  stored.set(key, before ?? (key === 'summaries' ? 'true' : 'line'));
}

// The row and the card heading summarize the same text, the task's description and never its result, in one request:
// the wider heading shows the row's summary, so both say the same thing.
const brief = 'README: real release screenshots for the deck, replacing the old mockups in the hero section';
const outcome = 'No file tools; README not edited';
asked.length = 0;
modes.length = 0;
made.length = 0;
const briefed = () => taskRow({ key: 'chat:readme', name: 'readme', description: brief, status: 'done', kind: 'edit', result: outcome }, true);
const listed = briefed();
listed.querySelector('.act__t').width = 120;
open(listed);
heading().width = 320;
fitTitles();
await idle();
assert.deepEqual(asked, [brief]);
assert.equal(modes.length, 1);
const relisted = briefed();
refresh(relisted);
assert.equal(heading().textContent, relisted.querySelector('.act__t').textContent);
assert.equal(heading().textContent, `short ${brief.slice(0, 6)}`);
assert.equal(heading().dataset.tip, brief);
// Every place that names a task, delegate, command or monitor takes its title from the one helper.
assert.equal(app.split('activityTitle(').length - 1, 6, 'activityTitle call sites');
for (const stray of ['task.description || task.name', 'command.description || commandTitle']) assert.equal(app.split(stray).length - 1, 0, stray);

// With descriptions on, every item gets one, also when its title and its source fit, fitted to the line it has.
stored.set('summary.descriptions', 'line');
asked.length = 0;
modes.length = 0;
made.length = 0;
const plain = () => taskRow({ key: 'chat:plain', name: 'plain', description: 'Fix the README', status: 'done', kind: 'edit' }, true);
open(plain());
const about = () => card.querySelector('.card__about');
assert.ok(about().classList.contains('is-quiet'));
fitTitles();
await idle();
assert.deepEqual(asked, ['Fix the README']);
assert.equal(modes[0], `about:${lineRoom(200, 'Fix the README'.length * 8, 'Fix the README'.length)}`);
refresh(plain());
assert.equal(about().textContent, 'short Fix th');
assert.ok(!about().classList.contains('is-quiet'));
assert.equal(heading().textContent, 'Fix the README');
// Measured again, a description that fits asks nothing more; it is cached for the next draw.
fitTitles();
await idle();
assert.equal(asked.length, 1);
stored.delete('summary.descriptions');

// A failed call keeps the original on one line and is logged.
broken = true;
made.length = 0;
const unsigned = () => taskRow({ key: 'chat:x', name: 'x', description: `unsigned ${title}`, status: 'done', kind: 'edit' }, true);
open(unsigned());
fitTitles();
await idle();
refresh(unsigned());
assert.equal(heading().textContent, `unsigned ${title}`);
assert.ok(heading().classList.contains('is-line'));
assert.deepEqual(errors, ['Not logged in']);
assert.match(read('../src/renderer/app.css'), /\.card__title\.is-line \{[^}]*white-space: nowrap;[^}]*text-overflow: ellipsis/);
console.log('details ok');
