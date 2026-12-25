import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);

assert.strictEqual(await require('./dist/main.js').loaded, 'hi');
