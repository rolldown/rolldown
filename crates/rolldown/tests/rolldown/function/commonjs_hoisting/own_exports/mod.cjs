'use strict';
exports.count = 0;
exports.increment = function (count) {
  // The parameter has the name of the export, so the export binding needs another name.
  exports.count += count;
  return exports.count;
};
module.exports.label = 'n';
exports.describe = () => module.exports.label + exports.count;
if (exports.count === 0) {
  exports.ready = true;
}
if (globalThis.NEVER) {
  exports.never = 1;
}
exports.init = () => {
  exports.late = 'late';
};
