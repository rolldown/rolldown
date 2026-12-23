exports.n = 1;
exports.log = function () {};
exports.install = function (fn) {
  this.log = fn;
};
exports.run = function () {
  exports.log();
};
