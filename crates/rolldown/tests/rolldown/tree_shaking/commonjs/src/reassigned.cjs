var Foo = class {};
Foo = function () {
  return this.value;
};
exports.Foo = Foo;
exports.value = 7;
