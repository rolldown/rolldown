globalThis.__guardedForwarderRan = true;
if (typeof module === 'object' && typeof exports === 'object' && module.exports) {
  var lib = (module.exports = require('./guarded_leaf.cjs'));
  lib.extra = 2;
  const readUsed = module.exports.used;
  globalThis.__guardedReadUsed = readUsed;
  if (module.exports[globalThis.__guardedKey]) globalThis.__guardedHit = true;
} else {
  module.exports = {};
}
