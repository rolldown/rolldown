import assert from 'node:assert';
import * as m from './dist/main.js';

assert.deepStrictEqual(m.logSteps, [
  [],
  ['esm'],
  ['esm', 'missing'],
  ['esm', 'missing', 'barrel'],
  ['esm', 'missing', 'barrel', 'cjs'],
  ['esm', 'missing', 'barrel', 'cjs', 'shared'],
]);
assert.deepStrictEqual(m.esmResults, [
  [true, 'a'],
  [true, 'b'],
  true,
  [true, 'hi ', 1],
  [true, 'c'],
  true,
  [true, 'd'],
  [true, 'e'],
  [true, 'f'],
  [true, 'g'],
  undefined,
  undefined,
  undefined,
  undefined,
  9,
  undefined,
  undefined,
  'HI',
  'HI',
  '42.0',
  'undefined',
  'undefined',
  ['undefined', 'tag ', 1],
]);
assert.deepStrictEqual(m.missingResults, [undefined, undefined, undefined, true]);
assert.deepStrictEqual(m.barrelResults, [
  false,
  false,
  [false, 'bar ', 3],
  [true, 'r'],
  [true, 'r2'],
  undefined,
]);
assert.deepStrictEqual(m.cjsResults, [
  [true, 'x'],
  [true, 'y'],
  [true, 'cjs ', 2],
  [true, 'z'],
  undefined,
  undefined,
  undefined,
  undefined,
  undefined,
  'WORLD',
  'WORLD',
  '7.0',
  undefined,
  'WORLD',
]);
assert.deepStrictEqual(m.sharedResults, [undefined, 'SHARED', true, [true, undefined, 'SHARED']]);
assert.strictEqual(m.dynamicKeyCalls, 0);
