import assert from 'node:assert/strict';
import {
  deckFrugalItems,
  frugalItem,
  isFrugalSettingsCommand,
  itemText,
  optionEntry,
  parseFrugalValue,
  projectFolders,
  projectName,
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

// View filtering: only valid items the Deck shows.
const payload = {
  version: 1,
  items: [
    { key: 'term_only', group: 'general', type: 'bool', value: true, views: ['terminal'] },
    { key: 'protect_tests', group: 'projects', type: 'bool', value: false, label_en: 'Protect tests', label_es: 'Proteger tests', help_en: 'Keep existing tests', help_es: 'Proteger tests existentes', views: ['deck', 'terminal'] },
    { key: 'heads_up', group: 'general', type: 'bool', value: true, label_en: 'Heads-up', views: ['deck'] },
    { key: 'handoff.tokens', group: 'general', type: 'number', value: 150000, views: ['deck'] },
    { key: 'commits.style', group: 'general', type: 'choice', value: 'ask', options: ['ask', 'always', 'never'], views: ['deck'] },
    { key: 'projects.root', group: 'projects', type: 'path', value: 'F:\\projects', views: ['deck'] },
    { key: 'broken', group: 'general', type: 'bool', value: 'yes', views: ['deck'] },
  ],
};

assert.deepEqual(deckFrugalItems(payload).map((item) => item.key), ['protect_tests', 'heads_up', 'handoff.tokens', 'commits.style', 'projects.root', 'broken']);
assert.deepEqual(deckFrugalItems(null), []);
assert.deepEqual(deckFrugalItems({ version: 1, items: [null, { group: 'general', views: ['deck'] }] }), []);

// One row's item: right key, right type, a value of that type.
assert.equal(frugalItem(payload, 'heads_up', 'bool').value, true);
assert.equal(frugalItem(payload, 'handoff.tokens', 'number').value, 150000);
assert.equal(frugalItem(payload, 'commits.style', 'choice').value, 'ask');
assert.equal(frugalItem(payload, 'projects.root', 'path').value, 'F:\\projects');
assert.equal(frugalItem(payload, 'term_only', 'bool'), undefined);
assert.equal(frugalItem(payload, 'heads_up', 'choice'), undefined);
assert.equal(frugalItem(payload, 'broken', 'bool'), undefined);
assert.equal(frugalItem(payload, 'missing', 'bool'), undefined);
assert.equal(frugalItem({ supported: false, reason: 'not-installed', items: payload.items }, 'heads_up', 'bool'), undefined);
assert.equal(frugalItem(null, 'heads_up', 'bool'), undefined);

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

// Value serialization and its inverse.
assert.equal(serializeFrugalValue('bool', true), 'true');
assert.equal(serializeFrugalValue('bool', false), 'false');
assert.equal(serializeFrugalValue('number', 200), '200');
assert.equal(serializeFrugalValue('path', 'F:\\frugal-deck'), 'F:\\frugal-deck');
assert.equal(parseFrugalValue('bool', 'true'), true);
assert.equal(parseFrugalValue('bool', 'false'), false);
assert.equal(parseFrugalValue('number', '200000'), 200000);
assert.equal(parseFrugalValue('choice', 'never'), 'never');
assert.equal(parseFrugalValue('path', 'F:\\frugal-deck'), 'F:\\frugal-deck');

// Project folders for protect_tests: no repeats (case and trailing separators ignored), junk dropped, capped.
assert.deepEqual(projectFolders(['F:\\a', 'f:\\A\\', '', null, 'F:\\b', 'F:/b', '/home/me/c']), ['F:\\a', 'F:\\b', '/home/me/c']);
assert.deepEqual(projectFolders(['a', 'b', 'c'], 2), ['a', 'b']);
assert.deepEqual(projectFolders([]), []);
assert.equal(projectName('F:\\frugal-deck'), 'frugal-deck');
assert.equal(projectName('/home/me/app/'), 'app');
assert.equal(projectName('C:\\'), 'C:');
assert.equal(projectName(''), '');

console.log('frugal-settings check ok');
