// Settings > Chats > Summaries: which texts get one, and the queue that asks for them. summary.rs makes and caches them.
export const SUMMARY_ITEMS = [
  ['tasks', 'line'], ['commands', 'line'], ['monitors', 'line'], ['delegates', 'line'], ['tabs', 'line'],
  ['failures', 'needed'], ['results', 'needed'], ['errors', 'needed'], ['notifications', 'needed'],
];
const DEFAULTS = Object.fromEntries(SUMMARY_ITEMS);
const MODES = ['off', 'line', 'needed'];
export const TOKENS_PER_TEXT = 700;
// After this many failures in a row (signed out, at a limit) the queue waits for the next settings change.
const MAX_FAILURES = 3;

// A run job is a command frugal ran, with no model.
export const taskItem = (task, delegate) => (task.kind === 'run' ? 'commands' : delegate ? 'delegates' : 'tasks');
// Shell commands stay commands in the background; an agent or MCP call left there is a task.
export const commandItem = (command) => (command.shell === 'Monitor' ? 'monitors' : ['Agent', 'MCP'].includes(command.shell) ? 'tasks' : 'commands');

// lookup answers each { text, mode } with null (it fits), its cached summary, or false; make answers { text } or { error }.
export function createSummaries({ storage, lookup, make, onChange = () => {}, onError = () => {}, concurrency = 2 }) {
  const known = new Map();
  let asking = [];
  let queue = [];
  let running = 0;
  let failures = 0;
  const enabled = () => storage.getItem('summaries') === 'true';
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
    while (enabled() && running < concurrency && failures < MAX_FAILURES && queue.length) {
      const entry = queue.shift();
      entry.state = 'busy';
      running++;
      Promise.resolve()
        .then(() => make(entry.text, entry.mode))
        .then((result) => {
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
      } else changed = settle(entry, answers[index]) || changed;
    });
    if (changed) onChange();
    pump();
  }

  return {
    enabled,
    mode,
    oneLine: (item) => enabled() && mode(item) === 'line',
    // What to show for a text now: its summary once there is one, else the text itself. Asks for what is missing.
    view(item, text) {
      const length = mode(item);
      if (!enabled() || length === 'off' || !text) return text;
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
    // How many of these [item, text] pairs would cost a call; also while the master switch is off.
    async pending(pairs) {
      const wanted = new Map();
      for (const [item, text] of pairs) {
        const length = mode(item);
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
      for (const [key, entry] of known) if (entry.state !== 'done' && entry.state !== 'busy') known.delete(key);
      onChange();
    },
  };
}
