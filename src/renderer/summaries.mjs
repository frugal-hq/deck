// Settings > Chats > Summaries: which texts get one, and the queue that asks for them. Local by default; with AI on, summary.rs makes and caches them.
export const SUMMARY_ITEMS = [
  ['tasks', 'line'], ['commands', 'line'], ['monitors', 'line'], ['delegates', 'line'], ['tabs', 'line'],
  // What a task, command or monitor is about, under its title in the details card: a line for every item, or as needed one or two
  // short lines for a complex one. New text, not a shorter one; off by default, since it costs tokens.
  ['descriptions', 'off'],
  ['failures', 'needed'], ['results', 'needed'], ['errors', 'needed'], ['notifications', 'needed'],
];
const DEFAULTS = Object.fromEntries(SUMMARY_ITEMS);
const MODES = ['off', 'line', 'needed'];
// A description is asked as "about:N" or "about:needed", for what the text is about rather than its shortened wording.
const lineMode = (item) => (item === 'descriptions' ? 'about' : 'line');
const neededMode = (item, wrapped) => (item === 'descriptions' ? 'about:needed' : wrapped ? 'needed:wrapped' : 'needed');
export const TOKENS_PER_TEXT = 700;
// summary.rs clamps a one-line request to the same range.
export const LINE_MIN = 12;
export const LINE_MAX = 80;
// A "needed" text may wrap to this many lines where it is drawn; summary.rs holds the same limit.
export const NEEDED_LINES = 4;
// The visual lines a drawn block takes, from its height and line height.
export const visualLines = (height, lineHeight) => (height > 0 && lineHeight > 0 ? Math.round(height / lineHeight) : 0);

// How many characters of a text fit its box: null when it fits, else its length scaled by the width it has, less a margin.
// clientWidth is the box, textWidth the text laid out in full (scrollWidth, with the ellipsis off the count).
export function lineCapacity(clientWidth, textWidth, length, margin = 2) {
  return textWidth > clientWidth ? lineRoom(clientWidth, textWidth, length, margin) : null;
}
// The characters one line of the box holds, whether or not the text fits it: null when nothing is measured.
export function lineRoom(clientWidth, textWidth, length, margin = 2) {
  if (!(clientWidth > 0) || !(textWidth > 0) || !(length > 0)) return null;
  return Math.min(LINE_MAX, Math.max(LINE_MIN, Math.floor((clientWidth / textWidth) * length) - margin));
}
// The characters to ask for a line item that is not drawn yet, from the room last measured for its kind of row (lineRoom, which
// keeps a margin of 2): null when nothing was measured or the text fits there. A description is asked for whatever its length.
export function lineChars(item, text, room) {
  if (!(room > 0) || !text) return null;
  return item === 'descriptions' || text.length > room + 2 ? room : null;
}

// Local summaries cost no tokens: the first sentence or meaningful line of a text, with its markup, ANSI codes and long paths
// stripped, cut at a word boundary to the characters the box holds. A 'needed' text is cut at this length unless it already fits.
export const NEEDED_CHARS = 240;
const PATH = /(?:[A-Za-z]:[\\/]|~?[\\/]|\.{1,2}[\\/])?(?:[^\s\\/:]+[\\/]){2,}[^\s\\/]*/g;
export function localSummary(text, chars) {
  const line = String(text ?? '')
    .replace(/\u001b\[[0-9;?]*[ -\/]*[@-~]/g, '')
    .split(/\r?\n/)
    .filter((row) => !/^\s*(```|~~~)/.test(row))
    .map((row) => row
      .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
      .replace(/^\s*(?:#{1,6}\s+|>+\s?|[-*+]\s+|\d+[.)]\s+)/, '')
      .replace(/(\*\*|__|~~)(.+?)\1/g, '$2')
      .replace(/\*(\S(?:.*?\S)?)\*/g, '$1')
      .replace(/`([^`]*)`/g, '$1')
      .replace(/<\/?[A-Za-z][^>]*>/g, ''))
    .find((row) => /[\p{L}\p{N}]/u.test(row));
  if (!line) return '';
  const flat = line.replace(PATH, (path) => (path.length > 24 ? `…/${path.split(/[\\/]/).filter(Boolean).pop()}` : path)).replace(/\s+/g, ' ').trim();
  const sentence = flat.match(/^.*?[.!?](?=\s|$)/)?.[0] ?? flat;
  if (!(chars > 0) || sentence.length <= chars) return sentence;
  const head = sentence.slice(0, chars - 1);
  const space = head.lastIndexOf(' ');
  const cut = sentence[chars - 1] === ' ' || space <= chars / 2 ? head : head.slice(0, space);
  return `${cut.replace(/[\s,;:.–-]+$/, '')}…`;
}
// What to show without AI: a line item needs the characters its box holds; a description is new text, so it stays as it is.
function localView(item, mode, text, chars) {
  if (item === 'descriptions') return text;
  if (mode === 'line') return chars > 0 ? localSummary(text, Math.round(chars)) || text : text;
  return chars === true || text.length > NEEDED_CHARS ? localSummary(text, NEEDED_CHARS) || text : text;
}

// After this many failures in a row (signed out, at a limit) the queue waits for the next settings change.
const MAX_FAILURES = 3;

// A run job is a command frugal ran, with no model.
export const taskItem = (task, delegate) => (task.kind === 'run' ? 'commands' : delegate ? 'delegates' : 'tasks');
// Shell commands stay commands in the background; an agent or MCP call left there is a task.
export const commandItem = (command) => (command.shell === 'Monitor' ? 'monitors' : ['Agent', 'MCP'].includes(command.shell) ? 'tasks' : 'commands');

// lookup answers each { text, mode } with null (it fits), its cached summary, or false; make answers { text } or { error, kind }.
// kind 'too-long' is a reply over the limit after a retry: the text keeps its original and no failure counts.
// A 'needed' item is asked as "needed:wrapped" when its block was measured wrapping past NEEDED_LINES; summary.rs then skips its own size rule.
// A one-line mode is asked as "line:N" ("about:N" for descriptions), N the characters the title has room for; view gives a line item no summary until it has N.
// progress() counts the work in the queue: done of total, and whether it is still moving. onProgress hears every change of it.
export function createSummaries({ storage, lookup, make, onChange = () => {}, onError = () => {}, onProgress = () => {}, concurrency = 2 }) {
  const known = new Map();
  let asking = [];
  let queue = [];
  let running = 0;
  let failures = 0;
  let total = 0;
  let finished = 0;
  // The master switch is on unless turned off; AI is its own opt-in, so only then do requests go out.
  const enabled = () => storage.getItem('summaries') !== 'false';
  const ai = () => storage.getItem('summaries.ai') === 'true';
  const usesAi = () => enabled() && ai();
  const mode = (item) => {
    const stored = storage.getItem(`summary.${item}`);
    return MODES.includes(stored) ? stored : DEFAULTS[item];
  };
  const keyOf = (text, length) => `${length}\n${text}`;
  const settle = (entry, summary) => {
    entry.state = 'done';
    if (typeof summary !== 'string' || summary === entry.text) return false;
    entry.summary = summary;
    return true;
  };

  function pump() {
    while (usesAi() && running < concurrency && failures < MAX_FAILURES && queue.length) {
      const entry = queue.shift();
      entry.state = 'busy';
      running++;
      Promise.resolve()
        .then(() => make(entry.text, entry.mode))
        .then((result) => {
          if (result?.kind === 'too-long') return void settle(entry, null);
          if (typeof result?.text !== 'string') throw new Error(result?.error);
          failures = 0;
          if (settle(entry, result.text)) onChange();
        })
        .catch((error) => {
          onError(error.message);
          entry.state = 'failed';
          failures++;
        })
        .finally(() => {
          running--;
          finished++;
          if (!queue.length && !running) total = finished = 0;
          onProgress();
          pump();
        });
    }
  }

  async function flush() {
    const batch = asking.splice(0);
    let answers;
    try {
      answers = await lookup(batch.map((entry) => ({ text: entry.text, mode: entry.mode })));
    } catch (error) {
      onError(String(error));
      for (const entry of batch) known.delete(keyOf(entry.text, entry.mode));
      return;
    }
    let changed = false;
    batch.forEach((entry, index) => {
      if (known.get(keyOf(entry.text, entry.mode)) !== entry) return; // Reset while the lookup ran.
      if (answers[index] === false) {
        entry.state = 'wait';
        queue.push(entry);
        total++;
      } else changed = settle(entry, answers[index]) || changed;
    });
    if (changed) onChange();
    onProgress();
    pump();
  }

  return {
    enabled,
    ai,
    mode,
    progress: () => ({ done: finished, total, active: usesAi() && failures < MAX_FAILURES && total > finished }),
    oneLine: (item) => enabled() && mode(item) === 'line',
    // What to show for a text now: its summary once there is one, else the text itself. Asks for what is missing.
    view(item, text, chars) {
      let length = mode(item);
      if (!enabled() || length === 'off' || !text) return text;
      if (!ai()) return localView(item, length, text, chars);
      if (length === 'line') {
        if (!(chars > 0)) return text;
        length = `${lineMode(item)}:${Math.round(chars)}`;
      } else if (length === 'needed') length = neededMode(item, chars);
      const key = keyOf(text, length);
      let entry = known.get(key);
      if (!entry) {
        entry = { text, mode: length, state: 'ask' };
        known.set(key, entry);
        asking.push(entry);
        if (asking.length === 1) queueMicrotask(flush);
      }
      return entry.summary ?? text;
    },
    // Asks at once for every [item, text, chars] that is missing, as view() does, so progress() counts the whole set from the start.
    prefetch(entries) {
      if (!usesAi()) return;
      for (const [item, text, chars] of entries) this.view(item, text, chars);
    },
    // How many of these [item, text] pairs would cost a call; also while the master switch is off.
    async pending(pairs) {
      const wanted = new Map();
      for (const [item, text] of pairs) {
        const length = mode(item) === 'line' ? lineMode(item) : mode(item) === 'needed' ? neededMode(item) : mode(item);
        if (text && length !== 'off') wanted.set(keyOf(text, length), { text, mode: length });
      }
      if (!wanted.size) return 0;
      return (await lookup([...wanted.values()])).filter((answer) => answer === false).length;
    },
    // After a settings change: drop what is waiting, so only what is still shown gets asked again.
    reset() {
      asking = [];
      queue = [];
      failures = 0;
      total = running;
      finished = 0;
      for (const [key, entry] of known) if (entry.state !== 'done' && entry.state !== 'busy') known.delete(key);
      onChange();
      onProgress();
    },
  };
}
