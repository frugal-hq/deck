import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { groupChats, buildTree, indexedHistory } from '../src/renderer/chats.mjs';

const sessions = [
  { id: 's1', chatId: 'c1', title: 'First', lastAt: '2026-01-03', pinned: false, space: 'Work', tags: ['a'], topic: 'T', parentId: null },
  { id: 's2', chatId: 'c1', title: 'Second', lastAt: '2026-01-02', pinned: true, space: null, tags: ['b', 'a'], topic: null, parentId: 's1' },
  { id: 's3', chatId: 'c2', title: 'Third', lastAt: '2026-01-01', pinned: false, space: null, tags: [], topic: 'U', parentId: null },
];

const chats = groupChats(sessions);
assert.equal(chats.length, 2);
assert.equal(chats[0].id, 's1');
assert.deepEqual(chats[0].earlier, [sessions[1]]);
assert.equal(chats[1].earlier.length, 0);
assert.equal(chats[0].pinned, true);
assert.equal(chats[0].space, 'Work');
assert.deepEqual(chats[0].tags, ['a', 'b']);
assert.equal(chats[0].topic, 'T');
assert.equal(chats[1].space, null);
assert.equal(chats[1].topic, 'U');

const headWins = groupChats([
  { id: 'a', chatId: 'x', lastAt: '2026', pinned: false, space: 'OlderSpace', tags: [], topic: 'OlderTopic', parentId: null },
  { id: 'b', chatId: 'x', lastAt: '2025', pinned: false, space: 'HeadSpace', tags: [], topic: 'HeadTopic', parentId: null },
]);
// newest first expected; but if input not sorted, head is first in list
assert.equal(headWins[0].space, 'OlderSpace');

const handGrouped = groupChats([
  { id: 'h1', chatId: 'y', lastAt: '2026', pinned: false, space: null, tags: [], topic: 'Auto', userGroup: null, parentId: null },
  { id: 'h2', chatId: 'y', lastAt: '2025', pinned: false, space: null, tags: [], topic: null, userGroup: 'Hand', parentId: null },
]);
// The first non-null user group wins over the automatic topic, and is exposed.
assert.equal(handGrouped[0].userGroup, 'Hand');
assert.equal(handGrouped[0].topic, 'Hand');

const treeChats = [
  { id: 'a', space: 'Client A' },
  { id: 'b' },
  { id: 'c' },
  { id: 'd' },
];
const tree = buildTree(treeChats, (chat) => (chat.id === 'd' ? 'b' : chat.id), { b: 'Work' });
assert.deepEqual(tree.workspaces, [
  { name: 'Client A', groups: [], chats: [treeChats[0]], spaces: [] },
  { name: 'Work', groups: [['b', [treeChats[1], treeChats[3]]]], chats: [], spaces: [] },
]);
assert.deepEqual(tree.groups, [['c', [treeChats[2]]]]);

const plain = buildTree(treeChats, (chat) => chat.id);
assert.deepEqual(plain.workspaces, [{ name: 'Client A', groups: [], chats: [treeChats[0]], spaces: [] }]);

// A workspace nests in another, created on the way if it holds nothing else; a loop leaves both on top.
const nested = buildTree(treeChats, (chat) => (chat.id === 'd' ? 'b' : chat.id), { b: 'Work' }, { work: 'Clients', 'client a': 'clients' });
assert.deepEqual(nested.workspaces.map((w) => [w.name, w.spaces.map((c) => c.name)]), [['Clients', ['Work', 'Client A']]]);
const looped = buildTree(treeChats, (chat) => chat.id, {}, { 'Client A': 'X', X: 'Client A' });
assert.deepEqual(looped.workspaces.map((w) => [w.name, w.spaces.length]), [['Client A', 0]]);
assert.deepEqual(plain.groups, [['b', [treeChats[1]]], ['c', [treeChats[2]]], ['d', [treeChats[3]]]]);

const renderer = readFileSync(new URL('../src/renderer/app.js', import.meta.url), 'utf8');
const rendererFunction = (name) => renderer.match(new RegExp(`^(?:async )?function ${name}\\([\\s\\S]*?^}`, 'm'))[0];
const historyFunctions = [
  renderer.match(/^const sessionsById = .*$/m)[0],
  ...['resumeSession', 'continueHandoff', 'updateHistory', 'reconcileHistory', 'refreshHistories'].map(rendererFunction),
].join('\n');
assert.match(rendererFunction('renderSessions'), /refreshHistories\(index\)/);

const root = { id: 'root', parentId: null };
const parent = { id: 'parent', parentId: 'root' };
const child = { id: 'child', parentId: 'parent' };
const sibling = { id: 'sibling', parentId: 'parent' };
const index = { sessions: [sibling, child, parent, root] };

for (const saved of [undefined, ['parent', 'child']]) {
  const opened = [];
  const resumeSession = runInNewContext(`${historyFunctions}\nresumeSession`, {
    currentIndex: index, chats: new Map(), indexedHistory, openChat: (options) => opened.push(options),
  });
  resumeSession(child, saved);
  assert.equal(opened[0].resume, true);
  assert.deepEqual([...opened[0].chain], ['root', 'parent']);
}

for (const carry of [true, false]) {
  const original = { id: 'parent', chain: [], handoff: { rules: { carry }, prompt: 'Continue', note: '', files: [] } };
  const chats = new Map([[original.id, original]]);
  const links = [];
  const roots = [];
  const loads = [];
  let removed = 0;
  const earlier = {
    observer: { unobserve() {} },
    panel: { querySelectorAll: () => [{ remove: () => removed++ }] },
  };
  const context = {
    currentIndex: { sessions: [parent, root] }, chats, indexedHistory,
    crypto: { randomUUID: () => 'child' },
    handoffMode: () => 'same',
    mentionOf: (path) => path,
    stopCountdown() {},
    savePendingHandoff() {},
    saveOpenChats() {},
    render() {},
    syncTerminalButton() {},
    closeChat: (id) => chats.delete(id),
    loadEarlier: (chat) => loads.push([...chat.chain]),
    t: (key) => key,
    rulesRoots: new Set(),
    loadExtChains() {},
    deck: {
      debugLog() {},
      link: (...args) => links.push(args),
      chainRulesRoot: async (id) => roots.push(id),
    },
    openChat: async (options) => {
      assert.equal(options.handoff.rules, carry);
      assert.deepEqual([...options.chain], ['parent']);
      chats.set(options.id, { ...options, shell: {}, earlier });
      return { ok: true };
    },
  };
  const { continueHandoff, refreshHistories } = runInNewContext(
    `${historyFunctions}\n({ continueHandoff, refreshHistories })`, context,
  );

  await continueHandoff(original);
  assert.deepEqual(loads, [['root', 'parent']]);
  assert.deepEqual(links, []);

  const older = { id: 'older', parentId: null };
  context.currentIndex = { sessions: [{ ...child, parentId: null }, parent, { ...root, parentId: 'older' }, older] };
  refreshHistories(context.currentIndex);
  assert.deepEqual(links, [['child', 'parent']]);
  assert.deepEqual(roots, carry ? [] : ['child']);
  assert.deepEqual(loads, [['root', 'parent'], ['older', 'root', 'parent']]);
  assert.equal(removed, 2);
  assert.equal(earlier.next, 2);

  context.currentIndex = { sessions: [child, ...context.currentIndex.sessions.slice(1)] };
  refreshHistories(context.currentIndex);
  assert.equal(chats.get('child').linkFrom, undefined);
  assert.equal(links.length, 1);
  assert.equal(loads.length, 2);
}

console.log('chats check ok');
