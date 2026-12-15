// Helpers for the Frugal plugin settings rows (each in its own Settings section) and the `/frugal:settings` composer interception.

/** Return true when a composer prompt is exactly `/frugal:settings` (trimmed). */
export const isFrugalSettingsCommand = (text) => typeof text === 'string' && text.trim() === '/frugal:settings';

/** Return only valid setting items whose `views` array includes `"deck"`. */
export function deckFrugalItems(payload) {
  if (!payload || !Array.isArray(payload.items)) return [];
  return payload.items.filter((item) => item && typeof item.key === 'string' && item.key && Array.isArray(item.views) && item.views.includes('deck'));
}

const VALUE_TYPES = {
  bool: (value) => typeof value === 'boolean',
  number: (value) => typeof value === 'number' && Number.isFinite(value),
  choice: (value) => typeof value === 'string',
  path: (value) => typeof value === 'string',
};

/** The Deck-visible item for a key, only when its type and value have the shape the row expects. */
export function frugalItem(payload, key, type) {
  if (payload?.supported === false) return undefined;
  const item = deckFrugalItems(payload).find((each) => each.key === key);
  return item && item.type === type && VALUE_TYPES[type]?.(item.value) ? item : undefined;
}

const noLookup = () => '';

/** Plugin text for a language: `<field>_<lang>` exact, then its base language (`es-PE` -> `es`). */
function pluginText(source, field, lang) {
  if (!source || typeof lang !== 'string' || !lang) return '';
  const tag = lang.toLowerCase();
  for (const suffix of [tag, tag.split('-')[0]]) {
    const exact = Object.keys(source).find((name) => name.toLowerCase() === `${field}_${suffix}`);
    if (exact && typeof source[exact] === 'string' && source[exact]) return source[exact];
  }
  return '';
}

/**
 * Pick localized label and help text for a setting item.
 * Order: Deck locale key (`lookup`), the plugin's text for the language, the plugin's English text, then the raw key (help: empty).
 */
export function itemText(item, lang, lookup = noLookup) {
  const label = lookup(`settings.frugal.item.${item.key}.label`) || pluginText(item, 'label', lang) || item.label_en || item.key;
  const help = lookup(`settings.frugal.item.${item.key}.help`) || pluginText(item, 'help', lang) || item.help_en || '';
  return { label, help };
}

/**
 * Extract { value, label } from a string or object choice option.
 * Order: Deck key for this item, Deck key for the value, the option's own text (object options), then the raw value.
 * Only the label is translated; `value` stays the raw value that `set` sends.
 */
export function optionEntry(option, lang, lookup = noLookup, itemKey = '') {
  const object = option && typeof option === 'object';
  const value = String(object ? option.value ?? '' : option ?? '');
  const known = (itemKey && lookup(`settings.frugal.option.${itemKey}.${value}`)) || lookup(`settings.frugal.option.${value}`);
  const own = object ? pluginText(option, 'label', lang) || option.label_en : '';
  return { value, label: known || own || value };
}

/** Serialize a control value for `settings.py set <key> <value>`. */
export function serializeFrugalValue(type, value) {
  if (type === 'bool') return value ? 'true' : 'false';
  return String(value ?? '');
}

/** The value a serialized `set` argument stands for, to keep the cached list right until it is read again. */
export function parseFrugalValue(type, text) {
  if (type === 'bool') return text === 'true';
  if (type === 'number') return Number(text);
  return String(text ?? '');
}

/** Project folders without repeats (case and trailing separators ignored), in the order given, at most `limit`. */
export function projectFolders(folders, limit = 40) {
  const seen = new Set();
  const list = [];
  for (const folder of folders) {
    if (typeof folder !== 'string' || !folder.trim()) continue;
    const key = folder.replace(/[\\/]+$/, '').replaceAll('\\', '/').toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    list.push(folder);
    if (list.length >= limit) break;
  }
  return list;
}

/** The last segment of a folder path, or the path itself when it has none (a drive root). */
export const projectName = (folder) => String(folder ?? '').split(/[\\/]/).filter(Boolean).at(-1) ?? String(folder ?? '');
