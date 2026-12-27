exports.hook = function () {};
exports.n = 1;
const bag = [exports];
exports.default = {
  set value(v) {
    bag[0].n = v;
  },
};
var self = exports;
exports.update = function () {
  self.default.value = 2;
};
