import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);

const shared = require('./dist/main.js');
assert.strictEqual(typeof shared, 'function');
assert.strictEqual(shared(), 'shared');
assert.strictEqual(await globalThis.__loaded, 'shared');
