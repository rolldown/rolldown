exports.self = function () {
  return this;
};
exports.nested = {
  self() {
    return this;
  },
};
exports.default = 'own';
