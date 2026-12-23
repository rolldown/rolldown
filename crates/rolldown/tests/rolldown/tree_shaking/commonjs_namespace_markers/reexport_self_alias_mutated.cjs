if (globalThis.__neverUseSelfAliasBranch) {
  module.exports = require('./fallback.cjs');
} else {
  module.exports = { value: 1 };
  module.exports.Lib = module.exports;
  module.exports.Lib.__esModule = true;
  module.exports.Lib.default = { value: 42 };
}
