// Data policies and benchmark scores of OpenCode's models, copied by hand from OpenCode docs and vendor pages.
// A score is listed only if its source page showed it on the catalog date.

// Only scores on this benchmark rank against each other; another one shows its own label and sorts after.
const RANKED = 'Terminal-Bench 2.1';
const score = (value, source) => ({ name: RANKED, score: value, source });
const deepseek = score(90.6, 'https://huggingface.co/deepseek-ai/DeepSeek-V4.1-Flash');

export const catalog = {
  asOf: '2026-12-01',
  policySource: 'https://opencode.ai/docs/console/models/',
  models: {
    'opencode/big-pickle': { policy: 'trains' },
    'opencode/deepseek-v4.1-flash': { benchmark: deepseek },
    'opencode/deepseek-v4.1-flash-free': { policy: 'zero', benchmark: deepseek },
    'opencode/flint-40b-free': { policy: 'trains' },
    'opencode/hy4-flash-free': { policy: 'zero' },
    'opencode/iceman-free': { policy: 'trains' },
    'opencode/mimo-v2.6-flash-free': { policy: 'feedback', benchmark: score(87.6, 'https://huggingface.co/XiaomiMiMo/MiMo-V2.6-Flash-RL') },
    'opencode/nemotron-3.5-lightning-free': { policy: 'nvidia', benchmark: score(24.58, 'https://huggingface.co/nvidia/NVIDIA-Nemotron-3.5-Lightning-30B-A3B-BF16') },
    'opencode/nemotron-3.5-super-vl-free': { policy: 'nvidia', benchmark: score(60.67, 'https://docs.nvidia.com/nemotron/latest/nemotron/super35/evaluate.html') },
    'opencode/seaglass-alpha-free': { policy: 'trains' },
    'opencode/tidepool-alpha-free': { policy: 'trains' },
  },
};

// The models OpenCode no longer lists. Without a listing nothing can be judged.
export const unavailableModels = (models, listed) => (listed?.length ? models.filter((model) => !listed.includes(model)) : []);

// OpenCode's own models drop the provider inside an OpenCode account; other providers keep theirs.
export const shortModel = (id) => id.replace(/^opencode\//, '');

// Ranked scores first, highest first; then other benchmarks, grouped by name; then the unscored, alphabetically.
export function sortByScore(ids, models = catalog.models) {
  const tier = (id) => (!models[id]?.benchmark ? 2 : models[id].benchmark.name === RANKED ? 0 : 1);
  return [...ids].sort((a, b) => {
    if (tier(a) !== tier(b) || tier(a) === 2) return tier(a) - tier(b) || a.localeCompare(b);
    const [x, y] = [models[a].benchmark, models[b].benchmark];
    return x.name.localeCompare(y.name) || y.score - x.score || a.localeCompare(b);
  });
}
