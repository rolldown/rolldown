exports.hook = function () {};
exports.n = 1;
exports._cfg = 42;
Object.assign(exports, {
  n: 2,
  hook() {
    this.n++;
    return this._cfg;
  },
});
