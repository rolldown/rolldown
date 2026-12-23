import assert from 'node:assert/strict'
import * as ns from './foo'
assert.deepEqual(
  ns,
  Object.defineProperty(
    {
      default: {
        x: 123,
      },
      x: 123,
    },
    Symbol.toStringTag,
    { value: 'Module' },
  ),
)
assert.equal(ns.foo, undefined)
