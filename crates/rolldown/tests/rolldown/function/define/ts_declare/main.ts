import assert from 'node:assert';

declare const __DEV__: boolean;

assert.strictEqual(__DEV__, false);
