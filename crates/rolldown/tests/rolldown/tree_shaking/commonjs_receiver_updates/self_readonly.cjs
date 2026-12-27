var self = exports;
exports.hook = function () {
  return Object.assign({}, self).LIMIT;
};
exports.LIMIT = 15;
Object.defineProperty(exports, 'other', {
  get() {
    return 7;
  },
});
Object.defineProperty(exports, 'onlySet', {
  enumerable: true,
  set() {},
});
