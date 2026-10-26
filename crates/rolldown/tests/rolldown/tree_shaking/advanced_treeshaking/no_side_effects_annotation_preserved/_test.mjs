import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_argument',
  'LIVE_result: 2',
  'LIVE_new_arrow: TypeError',
]);
