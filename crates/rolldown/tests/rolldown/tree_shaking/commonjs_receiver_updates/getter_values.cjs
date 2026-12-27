exports.hook = function () {};
exports.n = 1;
const bag = [exports];
Object.defineProperty(exports, 'value', {
  enumerable: true,
  get() {
    bag[0].n = 2;
    return 0;
  },
});
