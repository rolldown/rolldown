exports.hook = function () {};
exports.n = 1;
const bag = [exports];
exports.valueOf = function () {
  bag[0].n = 2;
  return 42;
};
