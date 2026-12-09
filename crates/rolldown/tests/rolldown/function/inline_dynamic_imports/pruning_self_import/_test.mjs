import assert from 'node:assert/strict';
import { load } from './dist/main.js';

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
  assert.equal(await load(), 'LIVE');
  assert.equal(observed, 'DEAD');
} finally {
  Promise.prototype.then = then;
}
