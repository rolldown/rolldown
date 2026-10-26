import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_operand',
  'LIVE_effect: true',
  'LIVE_escaped: true',
  'LIVE_before: true',
  'LIVE_after: false',
  'LIVE_tdz: ReferenceError',
]);
