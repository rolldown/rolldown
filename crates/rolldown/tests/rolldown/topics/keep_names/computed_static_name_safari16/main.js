import assert from 'node:assert';

// 'name' at runtime, but Rolldown does not know it. Rolldown always renames `Object` and
// `Promise`, so both classes get a `__name` call.
const key = ['na', 'me'].join('');

class Object {
  static get [key]() {
    return 42;
  }
}
assert.strictEqual(Object.name, 42);

var Promise = class {
  static [Symbol.iterator]() {}
};
assert.strictEqual(Promise.name, 'Promise');
