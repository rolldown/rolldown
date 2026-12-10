import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
assert.deepStrictEqual(Object.keys(require('./dist/main.js')), ['w']);
