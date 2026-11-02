import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_hoisted',
  'LIVE_write_only',
  'LIVE_field',
  'LIVE_closure',
  'LIVE_typeof_function',
  'LIVE_switch',
  'LIVE_eval',
]);
