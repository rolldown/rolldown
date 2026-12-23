globalThis.__guardedForwarderRan = true;
if (typeof module === 'object' && typeof exports === 'object' && module.exports) {
  module.exports = require('./guarded_leaf.cjs');
  const readUsed = module.exports.used;
  globalThis.__guardedReadUsed = readUsed;
} else {
  module.exports = {};
}
