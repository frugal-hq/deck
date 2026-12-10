import assert from 'node:assert/strict';
import { effectiveSet, setActive, emptyDiff, hasRules, chainOf, rulesRoot } from '../src/renderer/rules.mjs';

const none = { on: [], off: [] };
const sorted = (set) => [...set].sort();

// All chats -> workspace -> group -> the chat's own diff.
const global = ['github', 'postgres', 'sentry'];
const workspace = { on: ['figma'], off: ['sentry'] };
const group = { on: ['linear'], off: ['postgres'] };
assert.deepEqual(sorted(effectiveSet(global, [], none)), ['github', 'postgres', 'sentry']);
assert.deepEqual(sorted(effectiveSet(global, [workspace], none)), ['figma', 'github', 'postgres']);
assert.deepEqual(sorted(effectiveSet(global, [workspace, group], none)), ['figma', 'github', 'linear']);
// A scope's off list wins over another scope's on list.
assert.deepEqual(sorted(effectiveSet(['a'], [{ on: ['b'], off: [] }, { on: [], off: ['b'] }], none)), ['a']);
// The chat's diff goes last: it adds over a scope's off and turns off what a scope added.
assert.deepEqual(sorted(effectiveSet(global, [workspace, group], { on: ['postgres'], off: ['github', 'linear'] })), ['figma', 'postgres']);
assert.deepEqual(sorted(effectiveSet(global, [workspace, group])), ['figma', 'github', 'linear']);

// setActive keeps only what differs from the inherited set.
const inherited = effectiveSet(global, [workspace, group], none);
let diff = emptyDiff();
assert.equal(hasRules(diff), false);
diff = setActive(diff, 'mcp', 'github', false, inherited);
diff = setActive(diff, 'mcp', 'postgres', true, inherited);
diff = setActive(diff, 'plugins', 'hallmark@m', true, new Set());
assert.deepEqual(diff, { mcpOn: ['postgres'], mcpOff: ['github'], pluginsOn: ['hallmark@m'], pluginsOff: [] });
assert.deepEqual(chainOf(diff, 'mcp'), { on: ['postgres'], off: ['github'] });
assert.equal(hasRules(diff, 'plugins'), true);
assert.deepEqual(sorted(effectiveSet(global, [workspace, group], chainOf(diff, 'mcp'))), ['figma', 'linear', 'postgres']);
// Switching back drops the entry; setting what is inherited again adds none.
diff = setActive(diff, 'mcp', 'github', true, inherited);
diff = setActive(diff, 'mcp', 'postgres', false, inherited);
diff = setActive(diff, 'plugins', 'hallmark@m', false, new Set());
assert.deepEqual(diff, emptyDiff());
assert.deepEqual(setActive(emptyDiff(), 'mcp', 'github', true, inherited), emptyDiff());

// A rules root stops the walk up the parents; a normal handoff inherits the chain's root.
const parentOf = (id) => ({ c: 'b', b: 'a' })[id];
assert.equal(rulesRoot(parentOf, new Set(), 'c'), 'a');
assert.equal(rulesRoot(parentOf, new Set(['b']), 'c'), 'b');
assert.equal(rulesRoot(parentOf, new Set(['b']), 'a'), 'a');
assert.equal(rulesRoot(parentOf, new Set(), 'new'), 'new');

console.log('rules check ok');
