exports.log = function () {
  return 7;
};
exports.install = function (fn) {
  this.log = fn;
};
exports.extra = 'unused installer';
