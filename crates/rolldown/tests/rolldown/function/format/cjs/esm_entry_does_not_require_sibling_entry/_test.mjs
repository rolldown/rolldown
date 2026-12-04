import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);

globalThis.log = [];
const main = require('./dist/main.js');
// `main.js` imports nothing, so loading it must not run `other.js`.
assert.deepStrictEqual(globalThis.log, ['main']);
assert.strictEqual(main.value, 'main');

require('./dist/other.js');
assert.deepStrictEqual(globalThis.log, ['main', 'dep', 'other']);
