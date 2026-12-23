if (globalThis.__neverUseFallbackBranch) {
  module.exports = require('./fallback.cjs');
} else {
  module.exports = { __esModule: true, default: { value: 42 }, value: 1 };
}
