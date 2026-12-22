function bump() {
  this.version++;
}
exports.install = function () {
  this.update = bump;
};
exports.update = null;
exports.version = 1;
