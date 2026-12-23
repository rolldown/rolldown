if (globalThis.__neverUseExportsRebindBranch) {
  module.exports = require('./fallback.cjs');
} else {
  exports = { __esModule: true, default: { value: 42 }, value: 1 };
  module.exports = exports;
}
