exports.n = 1;
exports.hook = function () {};
exports.install = function () {
  this.hook = function () {
    this.n++;
  };
};
