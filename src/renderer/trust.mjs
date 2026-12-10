// Reads Claude Code's folder trust screen (its footer's case changed across versions). Any other screen, or a reworded one, returns null and the user answers it as usual.
const DOWN = '\x1b[B';
const ENTER = '\r';

export function trustPromptKey(lines) {
  if (!lines.includes('Accessing workspace:') || !lines.some((line) => /^enter to confirm/i.test(line))) return null;
  if (lines.some((line) => /^[❯>] Yes, I trust this folder$/.test(line))) return ENTER;
  if (lines.some((line) => /^[❯>] No, exit$/.test(line))) return DOWN;
  return null;
}
