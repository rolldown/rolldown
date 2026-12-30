import assert from 'node:assert/strict';

const counters = [];
for (let i = 0; i < 2; i++) {
  class Counter {
    static accessor value = i;
  }
  counters.push(Counter);
}

const [first, second] = counters;
assert.strictEqual(first.value, 0);
assert.strictEqual(second.value, 1);
first.value = 42;
assert.strictEqual(first.value, 42);
assert.strictEqual(second.value, 1);
