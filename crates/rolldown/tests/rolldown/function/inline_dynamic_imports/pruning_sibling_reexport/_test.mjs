import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { load, readSibling } from './dist/main.js';

const then = Promise.prototype.then;
let observed;
Promise.prototype.then = function (onFulfilled, onRejected) {
  if (typeof onFulfilled !== 'function') return then.call(this, onFulfilled, onRejected);
  return then.call(
    this,
    (value) => {
      if (value?.live === 'LIVE') observed = value.dead;
      return onFulfilled(value);
    },
    onRejected,
  );
};

try {
  assert.deepEqual(await Promise.all([load(), readSibling()]), ['LIVE', 'DEAD']);
  assert.equal(observed, 'DEAD');
} finally {
  Promise.prototype.then = then;
}

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(!code.includes('UNREAD_EXPORT'), 'prunes the getter with no other use');
