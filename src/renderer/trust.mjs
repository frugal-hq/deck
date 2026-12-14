// Reads the folder trust prompt. Reworded choices and other screens are left to the user.
const DOWN = '\x1b[B';
const ENTER = '\r';

export function trustPromptKey(lines, firstVisible = 0) {
  const heading = lines.lastIndexOf('Accessing workspace:');
  const visible = lines.slice(Math.max(heading + 1, firstVisible)).filter(Boolean);
  const [footer, yes, no, guide] = visible.slice(-4).reverse();
  if (heading < 0 || !/^enter to confirm · esc to cancel$/i.test(footer ?? '')) return null;
  // A short terminal scrolls the heading away. Require the rest of the original prompt.
  if (heading < firstVisible && (guide !== 'Security guide'
    || !lines.slice(heading + 1).some((line) => line.startsWith('Quick safety check:')))) return null;
  if (no === 'No, exit' && /^[❯>] Yes, I trust this folder$/.test(yes)) return ENTER;
  if (/^[❯>] No, exit$/.test(no) && yes === 'Yes, I trust this folder') return DOWN;
  return null;
}

export function terminalTrustPromptKey(term) {
  const buffer = term.buffer.active;
  const start = Math.max(0, buffer.baseY - term.rows);
  const firstVisible = buffer.baseY - start;
  const lines = Array.from({ length: firstVisible + term.rows }, (_, row) =>
    buffer.getLine(start + row)?.translateToString(true).trim() ?? '');
  return trustPromptKey(lines, firstVisible);
}
