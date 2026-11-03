import assert from 'node:assert';

import {
  keys,
  has,
  spread,
  forInKeys,
  json,
  assigned,
  getHolder,
  exported,
  exportedA,
  dynamicA,
  dynamicKeys,
  viaEval,
  restError,
} from './dist/main.js';
assert.deepStrictEqual(keys, ['LIVE_keys', 'a']);
assert.strictEqual(has('LIVE_in'), true);
assert.deepStrictEqual(Object.keys(spread), ['LIVE_spread', 'a']);
assert.deepStrictEqual(forInKeys, ['LIVE_for_in', 'a']);
assert.strictEqual(json, '{"LIVE_call":{"value":"LIVE_call"},"a":1}');
assert.deepStrictEqual(assigned, { value: 'LIVE_assign' });
assert.deepStrictEqual(Object.keys(getHolder().value), ['LIVE_return', 'a']);
assert.deepStrictEqual(Object.keys(exported), ['LIVE_exported', 'a']);
assert.strictEqual(exportedA, 1);
assert.strictEqual(dynamicA, 1);
assert.deepStrictEqual(await dynamicKeys, ['LIVE_dynamic', 'a']);
assert.deepStrictEqual(viaEval, { value: 'LIVE_eval' });
assert.strictEqual(restError, 'ReferenceError');
