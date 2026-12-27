exports.version = 1;
exports.update = function () {};
exports.install = function (fn) {
  this.update = fn;
};
