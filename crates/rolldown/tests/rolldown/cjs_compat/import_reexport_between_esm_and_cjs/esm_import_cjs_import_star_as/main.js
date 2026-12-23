import assert from 'node:assert/strict';
import * as ns from './commonjs.js';
assert.deepEqual(
  ns,
  Object.defineProperty(
    {
      default: {
        a: 1,
      },
      a: 1,
    },
    Symbol.toStringTag,
    { value: 'Module' },
  ),
);
