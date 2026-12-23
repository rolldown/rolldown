exports.n = 1;
exports._cfg = 42;
exports.hook = function () {};
exports.run = function () {
  return this.hook();
};
exports[['n'].pop()] = 2;
exports[['hook'].pop()] = function () {
  this.n++;
  return this._cfg;
};
