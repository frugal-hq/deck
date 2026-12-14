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

const isSpanish = (lang) => typeof lang === 'string' && lang.toLowerCase().startsWith('es');

/** Pick localized label and help text for a setting item. */
export function itemText(item, lang) {
  const es = isSpanish(lang);
  const label = (es ? item.label_es : item.label_en) || item.label_en || item.label_es || item.key;
  const help = (es ? item.help_es : item.help_en) || item.help_en || item.help_es || '';
  return { label, help };
}

/** Extract { value, label } from a string or object choice option. */
export function optionEntry(option, lang) {
  if (option && typeof option === 'object') {
    const value = String(option.value ?? '');
    const es = isSpanish(lang);
    const label = (es ? option.label_es : option.label_en) || option.label_en || option.label_es || value;
    return { value, label };
  }
  const value = String(option ?? '');
  return { value, label: value };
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
