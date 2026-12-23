function readVersion() {
  return 12;
}
Object.defineProperty(exports, 'version', { value: readVersion() });
exports.unused = 'UNUSED_VERSION';

// A data descriptor can replace a function that ignores its receiver.
exports.isUnbound = function () {};
Object.defineProperty(exports, 'isUnbound', {
  value: function () {
    'use strict';
    return this === undefined;
  },
});
