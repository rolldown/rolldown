exports.a = 'basic-ref-with-named-default-a';
exports.b = 'basic-ref-with-named-default-unused';
exports.read = read;
function read() {
  return 42;
}
exports.dead = function () {
  return this.b;
};
exports.Box = function (value) {
  this.value = value;
};
