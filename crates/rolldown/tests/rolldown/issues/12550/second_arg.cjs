function mutate(x, obj) {
  if (x) obj.n = 2;
}
exports.hook = function () {
  mutate(1, exports);
};
exports.n = 1;
