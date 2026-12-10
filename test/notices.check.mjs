import assert from 'node:assert/strict';
import { loginNotices, loginPrompt } from '../src/renderer/notices.mjs';

const rows = [
  { id: 'claude-mike', kind: 'claude', provider: 'claude', name: 'Mike', dismissed: null },
  { id: 'out-codex', kind: 'codex', provider: 'codex', name: 'out-codex', dismissed: 'session' },
  { id: 'out-grok', kind: 'grok', provider: 'grok', name: 'out-grok', dismissed: 'global' },
  { id: 'out-api', kind: 'api', name: '', dismissed: null },
];
assert.deepEqual(loginNotices(rows), [
  { id: 'claude-mike', kind: 'claude', name: 'Mike' },
  { id: 'out-api', kind: 'api', name: 'out-api' },
]);

// A missing plugin or a malformed answer shows nothing.
assert.deepEqual(loginNotices([]), []);
assert.deepEqual(loginNotices(null), []);
assert.deepEqual(loginNotices({ error: 'x' }), []);
assert.deepEqual(loginNotices([null, 3, { name: 'no id' }, { id: '' }]), []);

assert.equal(loginPrompt('claude-mike'), '/frugal:accounts login claude-mike\r');
assert.equal(loginPrompt('a b'), null);
assert.equal(loginPrompt('x\r/rm'), null);
console.log('notices ok');
