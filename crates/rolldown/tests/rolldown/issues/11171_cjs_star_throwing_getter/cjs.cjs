exports.foo = 0;
Reflect.defineProperty(exports, 'foo', {
  get() {
    throw new Error('getter failed');
  },
});
exports.bar = 1;
