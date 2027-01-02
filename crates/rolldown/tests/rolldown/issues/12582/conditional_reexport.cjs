if (globalThis.__usePrimary12582) {
  module.exports = require('./primary.cjs');
} else {
  module.exports = require('./fallback.cjs');
}
