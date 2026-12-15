import assert from 'node:assert/strict';
import {
  ACCOUNT_PLANS,
  FRUGAL_GROUPS,
  accountSetKey,
  deckFrugalItems,
  groupFrugalSettings,
  isFrugalSettingsCommand,
  itemText,
  optionEntry,
  serializeFrugalValue,
} from '../src/renderer/frugal-settings.mjs';

// Interception matcher: only exact trimmed `/frugal:settings`.
assert.equal(isFrugalSettingsCommand('/frugal:settings'), true);
assert.equal(isFrugalSettingsCommand('  /frugal:settings\n '), true);
assert.equal(isFrugalSettingsCommand('/frugal:settings now'), false);
assert.equal(isFrugalSettingsCommand('run /frugal:settings'), false);
assert.equal(isFrugalSettingsCommand('/frugal:accounts'), false);
assert.equal(isFrugalSettingsCommand(''), false);
assert.equal(isFrugalSettingsCommand(null), false);

// View filtering + canonical group ordering.
const payload = {
  version: 1,
  items: [
    { key: 'term_only', group: 'general', type: 'bool', value: true, views: ['terminal'] },
    { key: 'protect_tests', group: 'projects', type: 'bool', value: false, label_en: 'Protect tests', label_es: 'Proteger tests', help_en: 'Keep existing tests', help_es: 'Proteger tests existentes', views: ['deck', 'terminal'] },
    { key: 'heads_up', group: 'general', type: 'bool', value: true, label_en: 'Heads-up', views: ['deck'] },
    { key: 'handoff_k', group: 'performance', type: 'number', value: 150, views: ['deck'] },
    { key: 'main', group: 'accounts', type: 'account', value: { enabled: true, plan: 'auto' }, options: ACCOUNT_PLANS, views: ['deck'] },
    { key: 'extra', group: 'custom', type: 'choice', value: 'a', options: ['a', 'b'], views: ['deck'] },
  ],
};

assert.deepEqual(deckFrugalItems(payload).map((item) => item.key), ['protect_tests', 'heads_up', 'handoff_k', 'main', 'extra']);
assert.deepEqual(
  groupFrugalSettings(payload).map((entry) => [entry.group, entry.items.map((item) => item.key)]),
  [
    ['general', ['heads_up']],
    ['accounts', ['main']],
    ['performance', ['handoff_k']],
    ['projects', ['protect_tests']],
    ['custom', ['extra']],
  ],
);
assert.deepEqual(groupFrugalSettings(null), []);
assert.deepEqual(groupFrugalSettings({ version: 1, items: [null, { group: 'general', views: ['deck'] }] }), []);
assert.equal(FRUGAL_GROUPS.includes('safety'), true);

// Localized labels and options.
assert.deepEqual(itemText(payload.items[1], 'en'), { label: 'Protect tests', help: 'Keep existing tests' });
assert.deepEqual(itemText(payload.items[1], 'es-PE'), { label: 'Proteger tests', help: 'Proteger tests existentes' });
assert.deepEqual(itemText(payload.items[2], 'es'), { label: 'Heads-up', help: '' });
assert.deepEqual(optionEntry('ask', 'en'), { value: 'ask', label: 'ask' });
assert.deepEqual(optionEntry({ value: 'ask', label_en: 'Ask', label_es: 'Preguntar' }, 'es-ES'), { value: 'ask', label: 'Preguntar' });

// Label fallback: Deck key, plugin text for the language, plugin English, raw key.
const deck = { 'settings.frugal.item.heads_up.label': 'Aviso Deck', 'settings.frugal.item.heads_up.help': 'Ayuda Deck' };
const lookup = (key) => deck[key] ?? '';
const known = { key: 'heads_up', label_en: 'Heads-up', label_es: 'Heads-up ES', help_en: 'Help', help_es: 'Ayuda ES' };
assert.deepEqual(itemText(known, 'de', lookup), { label: 'Aviso Deck', help: 'Ayuda Deck' });
assert.deepEqual(itemText(known, 'es-PE'), { label: 'Heads-up ES', help: 'Ayuda ES' });
assert.deepEqual(itemText(known, 'de'), { label: 'Heads-up', help: 'Help' });
assert.deepEqual(itemText({ key: 'future', label_en: 'Future' }, 'ja', lookup), { label: 'Future', help: '' });
assert.deepEqual(itemText({ key: 'future', label_en: 'Future', label_ja: '未来' }, 'ja-JP', lookup), { label: '未来', help: '' });
assert.deepEqual(itemText({ key: 'future', label_en: 'Future', label_pt: 'Futuro', label_pt_BR: 'x' }, 'pt-BR', lookup), { label: 'Futuro', help: '' });
assert.deepEqual(itemText({ key: 'future' }, 'fr', lookup), { label: 'future', help: '' });

// Option labels: per-item Deck key, generic Deck key, own text of object options, raw value. The value is never translated.
const optionDeck = { 'settings.frugal.option.ask': 'Preguntar', 'settings.frugal.option.commits.style.ask': 'Preguntar siempre' };
const optionLookup = (key) => optionDeck[key] ?? '';
assert.deepEqual(optionEntry('ask', 'es', optionLookup, 'humanizer'), { value: 'ask', label: 'Preguntar' });
assert.deepEqual(optionEntry('ask', 'es', optionLookup, 'commits.style'), { value: 'ask', label: 'Preguntar siempre' });
assert.deepEqual(optionEntry('never', 'es', optionLookup, 'humanizer'), { value: 'never', label: 'never' });
assert.deepEqual(optionEntry({ value: 'x', label_en: 'X', label_es: 'Equis' }, 'es', optionLookup), { value: 'x', label: 'Equis' });
assert.deepEqual(optionEntry({ value: 'x', label_en: 'X' }, 'de', optionLookup), { value: 'x', label: 'X' });
assert.deepEqual(optionEntry({ value: 'ask', label_en: 'Ask' }, 'es', optionLookup), { value: 'ask', label: 'Preguntar' });

// Account keys and value serialization.
assert.equal(accountSetKey('claude-main', 'enabled'), 'account.claude-main.enabled');
assert.equal(accountSetKey('account.claude-main', 'plan'), 'account.claude-main.plan');
assert.equal(serializeFrugalValue('bool', true), 'true');
assert.equal(serializeFrugalValue('bool', false), 'false');
assert.equal(serializeFrugalValue('number', 200), '200');
assert.equal(serializeFrugalValue('path', 'F:\\frugal-deck'), 'F:\\frugal-deck');

console.log('frugal-settings check ok');
