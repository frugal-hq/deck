// Frugal's "account needs to sign in" notices: the rows of `notice list --json`, reduced to the ones still showing.
export function loginNotices(rows) {
  if (!Array.isArray(rows)) return [];
  return rows
    .filter((row) => row && typeof row.id === 'string' && row.id && !row.dismissed)
    .map((row) => ({ id: row.id, kind: typeof row.kind === 'string' ? row.kind : '', name: typeof row.name === 'string' && row.name ? row.name : row.id }));
}

// The prompt that signs an account in when the Deck has no login flow for it. An id with anything but word characters is never typed into a chat.
export const loginPrompt = (id) => (/^[\w-]+$/.test(id) ? `/frugal:accounts login ${id}\r` : null);
