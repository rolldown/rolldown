// @ts-nocheck
import assert from 'node:assert';
import { modules1, modules2 } from './dist/main';

assert.strictEqual(modules1['./dir/index.js'], 'dir');
assert.strictEqual(modules2['./dir/index.js'], "export default 'dir';\n");
