exports.__proto__ = {
  set foo(value) {
    (globalThis.log ||= []).push('proto');
  },
};
exports.foo = 1;
