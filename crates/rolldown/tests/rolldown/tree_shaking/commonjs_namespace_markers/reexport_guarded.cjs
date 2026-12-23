globalThis.__guardedForwarderRan = true;
if (typeof module === 'object' && typeof exports === 'object' && module.exports) {
  module.exports = require('./guarded_leaf.cjs');
} else {
  module.exports = {};
}
