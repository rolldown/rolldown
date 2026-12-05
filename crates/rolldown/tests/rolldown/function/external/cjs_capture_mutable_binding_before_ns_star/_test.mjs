import assert from 'node:assert';
import { createRequire } from 'node:module';

globalThis.order = [];
delete globalThis.setValue;
const require = createRequire(import.meta.url);
require('./dist/e1.js');
assert.deepStrictEqual(globalThis.order, ['ext1', 'ext0', 'snapshot:0', 'ns:true']);
