import assert from 'node:assert/strict';
import { catalog, shortModel, sortByScore, unavailableModels } from '../src/renderer/opencode-models.mjs';

const mine = ['opencode/beam-free', 'opencode/big-pickle'];
assert.deepEqual(unavailableModels(mine, ['opencode/big-pickle']), ['opencode/beam-free']);
assert.deepEqual(unavailableModels(mine, null), []);
assert.deepEqual(unavailableModels(mine, []), []);
assert.deepEqual(['opencode/beam-free', 'openrouter/opencode/x'].map(shortModel), ['beam-free', 'openrouter/opencode/x']);

assert.deepEqual(sortByScore([
  'opencode/zeta', 'opencode/nemotron-3.5-lightning-free', 'opencode/big-pickle', 'opencode/deepseek-v4.1-flash-free', 'opencode/mimo-v2.6-flash-free',
]), [
  'opencode/deepseek-v4.1-flash-free', 'opencode/mimo-v2.6-flash-free', 'opencode/nemotron-3.5-lightning-free', 'opencode/big-pickle', 'opencode/zeta',
]);

const mixed = {
  low: { benchmark: { name: 'Terminal-Bench 2.1', score: 1 } },
  other: { benchmark: { name: 'Terminal-Bench 4.0', score: 99 } },
};
assert.deepEqual(sortByScore(['a', 'other', 'low'], mixed), ['low', 'other', 'a']);

assert.match(catalog.asOf, /^\d{4}-\d\d-\d\d$/);
for (const { benchmark } of Object.values(catalog.models)) if (benchmark) assert.match(benchmark.source, /^https:\/\//);

console.log('opencode checks passed');
