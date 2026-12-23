exports.value = 42;
if (globalThis.__neverUseDetachedExportsBranch) {
  module.exports = require('./fallback.cjs');
} else {
  module.exports = { __esModule: true, value: 1 };
  module.exports.default = exports;
}
