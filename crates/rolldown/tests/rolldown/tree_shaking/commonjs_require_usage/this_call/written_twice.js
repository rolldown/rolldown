exports.method = () => 'first';
exports.method = function () {
  return this.other;
};
exports.other = 'written-twice-other';
