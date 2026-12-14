import assert from 'node:assert/strict';
import { terminalTrustPromptKey, trustPromptKey } from '../src/renderer/trust.mjs';

const screen = (...options) => ['Accessing workspace:', '', 'C:\\Windows\\Web', '', 'Security guide', '', ...options, '', 'Enter to confirm · Esc to cancel'];

assert.equal(trustPromptKey(screen('❯ No, exit', 'Yes, I trust this folder')), '\x1b[B');
assert.equal(trustPromptKey(screen('No, exit', '❯ Yes, I trust this folder')), '\r');
assert.equal(trustPromptKey(screen('> No, exit', 'Yes, I trust this folder')), '\x1b[B');
assert.equal(trustPromptKey(screen('No, exit', '> Yes, I trust this folder')), '\r');

// Newer Claude Code versions write the footer in lowercase.
assert.equal(trustPromptKey([...screen('> No, exit', 'Yes, I trust this folder').slice(0, -1), 'enter to confirm · esc to cancel']), '\x1b[B');

// A reworded prompt or a chat that merely quotes the option is left to the user.
assert.equal(trustPromptKey(screen('❯ Leave', 'Trust')), null);
assert.equal(trustPromptKey(['❯ Yes, I trust this folder']), null);
assert.equal(trustPromptKey(['Accessing workspace:', '❯ Yes, I trust this folder']), null);
assert.equal(trustPromptKey(screen('● ❯ Yes, I trust this folder')), null);

// Claude Code 2.1.346 on a 60-by-14 terminal scrolls the heading above the viewport.
const home = [
  '', '─'.repeat(60), 'Accessing workspace:', 'C:\\Users\\Guts',
  'Quick safety check: Is this a project you created or one',
  'you trust? (Like your own code, a well-known open source',
  'project, or work from your team). If not, take a moment to',
  "review what's in this folder first.",
  "Claude Code'll be able to read, edit, and execute files",
  'here. This is your home folder, so Yes lasts for this',
  'session only.', '', 'Trusting this folder loads .claude/settings.json.',
  'Security guide', '', '❯ No, exit', 'Yes, I trust this folder', '',
  'enter to confirm · esc to cancel',
];
const terminal = (lines) => ({
  rows: 14,
  buffer: { active: {
    baseY: lines.length - 14, viewportY: lines.length - 14,
    getLine: (row) => ({ translateToString: () => lines[row] }),
  } },
});
assert.equal(terminalTrustPromptKey(terminal(home)), '\x1b[B');
const selected = home.with(15, 'No, exit').with(16, '❯ Yes, I trust this folder');
assert.equal(terminalTrustPromptKey(terminal(selected)), '\r');
assert.equal(terminalTrustPromptKey(terminal([...home, 'Claude Code is ready'])), null);
assert.equal(terminalTrustPromptKey(terminal(home.with(4, 'A transcript quoting a trust screen'))), null);
assert.equal(terminalTrustPromptKey(terminal(home.with(16, 'Yes, I trust this folder and its repository'))), null);

console.log('trust ok');
