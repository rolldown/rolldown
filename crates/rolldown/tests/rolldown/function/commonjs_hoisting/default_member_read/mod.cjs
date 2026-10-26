exports.a = 1;
exports.f = () => 'f';
exports.obj = { x: 3 };
function g() {
  return 'g';
}
exports.g = g;
// A class reads its own `this`, which a call through the default import cannot change.
exports.Box = class {
  constructor(value) {
    this.value = value;
  }
  get() {
    return this.value;
  }
};
class Counter {
  static count = 0;
  static {
    exports.next = () => ++this.count;
  }
}
