var self = exports;
exports.hook = function () {
  Object.defineProperty(self, 'n', { value: 2, configurable: true });
};
exports.n = 1;
