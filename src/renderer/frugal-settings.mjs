// Helpers for the Frugal settings tab and `/frugal:settings` composer interception.

export const FRUGAL_GROUPS = ['general', 'delegation', 'accounts', 'performance', 'projects', 'safety'];
export const ACCOUNT_PLANS = ['auto', 'free', 'basic', 'paid'];

/** Return true when a composer prompt is exactly `/frugal:settings` (trimmed). */
export const isFrugalSettingsCommand = (text) => typeof text === 'string' && text.trim() === '/frugal:settings';

/** Return only valid setting items whose `views` array includes `"deck"`. */
export function deckFrugalItems(payload) {
  if (!payload || !Array.isArray(payload.items)) return [];
  return payload.items.filter((item) => item && typeof item.key === 'string' && item.key && Array.isArray(item.views) && item.views.includes('deck'));
}

/** Group Deck-visible items in canonical group order, preserving item order within each group. */
export function groupFrugalSettings(payload) {
  const buckets = new Map(FRUGAL_GROUPS.map((group) => [group, []]));
  for (const item of deckFrugalItems(payload)) {
    const group = typeof item.group === 'string' && item.group ? item.group : 'general';
    if (!buckets.has(group)) buckets.set(group, []);
    buckets.get(group).push(item);
  }
  return [...buckets.entries()].filter(([, items]) => items.length > 0).map(([group, items]) => ({ group, items }));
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

/** Build the `account.<id>.<field>` key for an account-type setting item. */
export function accountSetKey(itemKey, field) {
  const key = String(itemKey ?? '');
  const base = key.startsWith('account.') ? key : `account.${key}`;
  return `${base}.${field}`;
}

/** Serialize a control value for `settings.py set <key> <value>`. */
export function serializeFrugalValue(type, value) {
  if (type === 'bool') return value ? 'true' : 'false';
  return String(value ?? '');
}
