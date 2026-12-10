import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createNotifications, readSettings, isSticky } from '../src/renderer/notifications.mjs';

const stored = new Map();
const storage = { getItem: (key) => stored.get(key) ?? null };

// A clock the test moves by hand.
let time = 0;
let timers = [];
const clock = {
  now: () => time,
  schedule: (run, ms) => {
    const timer = { run, at: time + ms };
    timers.push(timer);
    return timer;
  },
  cancel: (timer) => { timers = timers.filter((entry) => entry !== timer); },
  advance(ms) {
    time += ms;
    for (const timer of timers.filter((entry) => entry.at <= time)) {
      timers = timers.filter((entry) => entry !== timer);
      timer.run();
    }
  },
};
let changes = 0;
const create = () => createNotifications({ storage, onChange: () => changes++, ...clock });
const chat = (n, extra = {}) => ({ key: `chat:${n}`, kind: 'chat', tone: 'ok', title: `Chat ${n} finished`, ...extra });
const titles = (notes) => notes.view().items.map((item) => item.title);

// Defaults: bottom right, 8 s, 3 at once, kinds 1-4 on and account off.
assert.deepEqual(readSettings(storage), {
  position: 'bottom-right', duration: 8, max: 3, system: false,
  kinds: { progress: true, chat: true, failed: true, update: true, account: false },
});
stored.set('notify.position', 'top-left');
stored.set('notify.duration', '15');
stored.set('notify.max', '5');
stored.set('notify.system', 'true');
stored.set('notify.kind.account', 'true');
stored.set('notify.kind.chat', 'false');
const custom = readSettings(storage);
assert.equal(custom.position, 'top-left');
assert.equal(custom.duration, 15);
assert.equal(custom.max, 5);
assert.equal(custom.system, true);
assert.deepEqual([custom.kinds.account, custom.kinds.chat], [true, false]);
// A value that is not a choice falls back to the default.
stored.set('notify.position', 'middle');
stored.set('notify.duration', '3');
stored.set('notify.max', '9');
assert.deepEqual([readSettings(storage).position, readSettings(storage).duration, readSettings(storage).max], ['bottom-right', 8, 3]);
stored.clear();
assert.deepEqual([isSticky('progress'), isSticky('failed'), isSticky('chat'), isSticky('update'), isSticky('account')], [true, true, false, false, false]);

// A kind that is off shows nothing; account is off by default.
let notes = create();
assert.equal(notes.show({ key: 'account:x', kind: 'account', title: 'Switched' }), null);
assert.equal(notes.view().items.length, 0);
stored.set('notify.kind.chat', 'false');
assert.equal(notes.show(chat(1)), null);
stored.clear();

// The same event is one notice, refreshed in place.
const first = notes.show(chat(1));
assert.equal(notes.show(chat(1, { title: 'Chat 1 is waiting' })), first);
assert.deepEqual(titles(notes), ['Chat 1 is waiting']);

// A chat notice closes after the duration; refreshing starts the time again.
clock.advance(5000);
notes.show(chat(1));
clock.advance(5000);
assert.equal(notes.view().items.length, 1);
clock.advance(3000);
assert.equal(notes.view().items.length, 0);

// Progress and failures never close by the clock; the update notice does.
notes.show({ key: 'progress', kind: 'progress', title: 'Summarizing', progress: { done: 1, total: 4 } });
notes.show({ key: 'failed:a', kind: 'failed', tone: 'bad', title: 'Delegate failed' });
notes.show({ key: 'update:1.2.0', kind: 'update', title: 'Deck 1.2.0 is ready' });
clock.advance(60 * 60 * 1000);
assert.deepEqual(titles(notes), ['Summarizing', 'Delegate failed']);
notes.close(notes.view().items[1].id);
assert.deepEqual(titles(notes), ['Summarizing']);

// The progress notice follows the queue and goes when it empties or stalls.
notes.syncProgress({ done: 2, total: 4, active: true }, 'Summarizing');
assert.deepEqual(notes.view().items[0].progress, { done: 2, total: 4 });
assert.equal(notes.view().items.length, 1);
notes.syncProgress({ done: 4, total: 4, active: false }, 'Summarizing');
assert.equal(notes.view().items.length, 0);
notes.syncProgress({ done: 0, total: 0, active: true }, 'Summarizing');
assert.equal(notes.view().items.length, 0);

// Until closed: nothing closes by the clock.
stored.set('notify.duration', '0');
notes.show(chat(2));
clock.advance(60 * 60 * 1000);
assert.deepEqual(titles(notes), ['Chat 2 finished']);
notes.closeKey('chat:2');
assert.equal(notes.view().items.length, 0);
stored.clear();

// Over the maximum, the older ones fold into "+N more", which expands and folds back.
notes = create();
for (const n of [1, 2, 3, 4, 5]) notes.show(chat(n, { title: `Chat ${n}` }));
let view = notes.view();
assert.deepEqual([view.items.map((item) => item.title), view.more, view.collapsible], [['Chat 3', 'Chat 4', 'Chat 5'], 2, false]);
notes.toggleExpanded();
view = notes.view();
assert.deepEqual([view.items.length, view.more, view.collapsible], [5, 0, true]);
notes.toggleExpanded();
assert.equal(notes.view().more, 2);
// Closing a shown one brings an older one back; the row goes when nothing is hidden.
notes.close(notes.view().items[2].id);
assert.deepEqual([titles(notes), notes.view().more], [['Chat 2', 'Chat 3', 'Chat 4'], 1]);
notes.toggleExpanded();
notes.close(notes.view().items[0].id);
assert.deepEqual([notes.view().items.length, notes.view().more, notes.view().collapsible], [3, 0, false]);
stored.set('notify.max', '2');
assert.deepEqual([notes.view().items.length, notes.view().more], [2, 1]);
stored.clear();

// Timers hold while the stack is paused, and the time left carries on after.
notes = create();
notes.show(chat(1));
clock.advance(6000);
notes.pause(true);
clock.advance(60 * 60 * 1000);
assert.equal(notes.view().items.length, 1);
notes.pause(false);
clock.advance(1000);
assert.equal(notes.view().items.length, 1);
clock.advance(1500);
assert.equal(notes.view().items.length, 0);

// A notice shown while paused starts its time when the pause ends.
notes.pause(true);
notes.show(chat(7));
clock.advance(60 * 1000);
assert.equal(notes.view().items.length, 1);
notes.pause(false);
clock.advance(8000);
assert.equal(notes.view().items.length, 0);

// Switching a kind off removes its notices; a new duration applies to the ones that can close.
notes.show(chat(8));
notes.show({ key: 'failed:b', kind: 'failed', tone: 'bad', title: 'Failed' });
stored.set('notify.kind.chat', 'false');
notes.apply();
assert.deepEqual(titles(notes), ['Failed']);
stored.clear();
notes.show(chat(9));
stored.set('notify.duration', '5');
notes.apply();
clock.advance(5000);
assert.deepEqual(titles(notes), ['Failed']);
assert.ok(changes > 0);

// The stack anchors to the corners of the whole window, clear of its edges, with the top corners below the tab bar,
// above the sidebar and the details panel rather than offset past them.
const css = readFileSync(new URL('../src/renderer/app.css', import.meta.url), 'utf8').split('\n');
const notifyRules = css.filter((rule) => rule.startsWith('.notify {') || rule.startsWith('.notify['));
const base = notifyRules.find((rule) => rule.startsWith('.notify {'));
assert.ok(base.includes('position: fixed') && base.includes('z-index: var(--z-toast)'), base);
assert.ok(notifyRules.includes('.notify[data-position$="left"] { left: var(--space-md); }'));
assert.ok(notifyRules.includes('.notify[data-position$="right"] { right: var(--space-md); }'));
assert.ok(notifyRules.includes('.notify[data-position^="bottom"] { bottom: var(--space-md); }'));
assert.ok(notifyRules.some((rule) => rule.startsWith('.notify[data-position^="top"]') && rule.includes('top: calc(var(--size-chrome) + var(--space-md))')));
assert.ok(!notifyRules.some((rule) => /--side-w|--sidebar-width|--info-width/.test(rule)));
// Bottom corners grow upward and top corners downward, so a new notice always sits at the corner.
assert.ok(notifyRules.some((rule) => rule.startsWith('.notify[data-position^="top"]') && rule.includes('flex-direction: column-reverse')));
// A child of body, so no pane or panel holds it.
const html = readFileSync(new URL('../src/renderer/index.html', import.meta.url), 'utf8');
assert.match(html, /\n<div id="notify-stack" class="notify"/);
console.log('notifications ok');
