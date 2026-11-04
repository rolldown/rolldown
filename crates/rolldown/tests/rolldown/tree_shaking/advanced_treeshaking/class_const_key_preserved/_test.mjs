import assert from 'node:assert';

const { objectKeyThrows } = await import('./dist/main.js');
assert.deepStrictEqual(globalThis.log, ['LIVE_tdz', 'LIVE_flag']);
assert.strictEqual(await objectKeyThrows, true);
