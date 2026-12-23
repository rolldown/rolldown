import assert from 'node:assert';
import list from './list.json';

assert.deepStrictEqual(list, ['b']);
assert.deepStrictEqual(require('./list.json'), ['b']);
globalThis.__lazy_export_import_and_require_patch_ran = true;
