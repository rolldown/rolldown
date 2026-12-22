import assert from 'node:assert';
import { modules1, modules2 } from './dist/main';

assert.deepStrictEqual(Object.keys(modules1), ['./dir/pages/a.js', './dir/pages/b.js']);
assert.deepStrictEqual(Object.keys(modules2), ['./node_modules/dep/a.js']);
