exports.version = 1;
exports.secret = 42;
exports.hook = function () {};
exports.run = function () {
  return this.hook();
};
