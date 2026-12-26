Object.defineProperties(exports, {
  __esModule: { value: true },
  [Symbol.toStringTag]: { value: 'Module' },
});
exports.default = {};
exports.version = 1;
exports.update = function () {};
exports.install = function (fn) {
  this.update = fn;
};
