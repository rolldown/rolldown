exports.make = function () {
  return 42;
};
Object.defineProperty(exports, 'flag', { __proto__: null, value: 1 });
Object.defineProperty(exports, 'cfg', {
  get() {
    return this.make();
  },
  set: undefined,
});
exports.read = function () {
  return this.cfg;
};
exports.extra = 'unused';
