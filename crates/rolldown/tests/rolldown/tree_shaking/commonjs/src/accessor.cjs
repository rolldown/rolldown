exports.make = function () {
  return 42;
};
Object.defineProperty(exports, 'cfg', {
  get() {
    return this.make();
  },
});
exports.read = function () {
  return this.cfg;
};
exports.extra = 'unused';
