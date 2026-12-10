// In-app notifications: which kinds show, how many at once, when one closes and what the stack holds. app.js draws it and feeds it.
export const KINDS = ['progress', 'chat', 'failed', 'update', 'account'];
const KIND_DEFAULTS = { progress: true, chat: true, failed: true, update: true, account: false };
export const POSITIONS = ['top-left', 'top-right', 'bottom-left', 'bottom-right'];
// Seconds a notice stays; 0 is until the person closes it.
export const DURATIONS = ['5', '8', '15', '0'];
export const MAX_VISIBLE = ['2', '3', '5'];
const DEFAULTS = { position: 'bottom-right', duration: '8', max: '3' };
// Progress ends on its own and a failure needs a decision, so neither closes by the clock.
const STICKY = new Set(['progress', 'failed']);
export const isSticky = (kind) => STICKY.has(kind);

// The settings, read from storage each time, like the summaries settings.
export function readSettings(storage) {
  const choose = (name, choices) => {
    const stored = storage.getItem(`notify.${name}`);
    return choices.includes(stored) ? stored : DEFAULTS[name];
  };
  const kinds = Object.fromEntries(KINDS.map((kind) => {
    const stored = storage.getItem(`notify.kind.${kind}`);
    return [kind, stored === null ? KIND_DEFAULTS[kind] : stored === 'true'];
  }));
  return {
    position: choose('position', POSITIONS),
    duration: Number(choose('duration', DURATIONS)),
    max: Number(choose('max', MAX_VISIBLE)),
    system: storage.getItem('notify.system') === 'true',
    kinds,
  };
}

// The stack, oldest first. A notice is { key, kind, tone, title, body, actions, progress }; the same key is the same event.
// now, schedule and cancel stand in for Date.now, setTimeout and clearTimeout.
export function createNotifications({ storage, onChange = () => {}, now = Date.now, schedule = setTimeout, cancel = clearTimeout }) {
  let items = [];
  let expanded = false;
  let paused = false;
  let lastId = 0;
  const settings = () => readSettings(storage);

  function arm(item) {
    cancel(item.timer);
    item.timer = null;
    if (!item.remaining || paused) return;
    item.startedAt = now();
    item.timer = schedule(() => close(item.id), item.remaining);
  }
  function changed() {
    if (items.length <= settings().max) expanded = false;
    onChange();
  }
  function close(id) {
    const item = items.find((entry) => entry.id === id);
    if (!item) return;
    cancel(item.timer);
    items = items.filter((entry) => entry !== item);
    changed();
  }
  const closeWhere = (test) => {
    for (const item of items.filter(test)) close(item.id);
  };

  return {
    // Shows a notice, or refreshes the one with the same key and starts its time again. null when its kind is off.
    show({ key, kind, tone = 'accent', title, body = '', actions = [], progress = null, sticky = false }) {
      if (!settings().kinds[kind]) return null;
      let item = items.find((entry) => entry.key === key);
      if (item) Object.assign(item, { kind, tone, title, body, actions, progress, sticky });
      else {
        item = { id: ++lastId, key, kind, tone, title, body, actions, progress, sticky, timer: null };
        items.push(item);
      }
      item.remaining = sticky || isSticky(kind) ? null : settings().duration * 1000 || null;
      arm(item);
      changed();
      return item.id;
    },
    // The summaries queue: one notice while it has work, gone when it ends. counts is { done, total, active }.
    syncProgress(counts, title, body = '') {
      if (!counts?.active || !(counts.total > 0)) return this.closeKey('progress');
      this.show({ key: 'progress', kind: 'progress', title, body, progress: { done: counts.done, total: counts.total } });
    },
    close,
    closeKey: (key) => closeWhere((item) => item.key === key),
    // After a settings change: what is switched off goes away.
    apply() {
      const { kinds } = settings();
      closeWhere((item) => !kinds[item.kind]);
      for (const item of items) if (!item.sticky && !isSticky(item.kind)) item.remaining = settings().duration * 1000 || null;
      for (const item of items) arm(item);
      changed();
    },
    // Time stops while the pointer is on the stack or the window is in the background.
    pause(on) {
      if (paused === on) return;
      paused = on;
      for (const item of items) {
        if (on && item.timer) {
          item.remaining = Math.max(0, item.remaining - (now() - item.startedAt));
          cancel(item.timer);
          item.timer = null;
        } else if (!on) arm(item);
      }
    },
    toggleExpanded() {
      expanded = !expanded;
      changed();
    },
    // What to draw, oldest first: the newest "max", and how many older ones the "+N more" row stands for.
    view() {
      const { max } = settings();
      const hidden = expanded ? 0 : Math.max(0, items.length - max);
      return { items: items.slice(hidden), more: hidden, collapsible: expanded && items.length > max };
    },
    has: (key) => items.some((item) => item.key === key),
  };
}
