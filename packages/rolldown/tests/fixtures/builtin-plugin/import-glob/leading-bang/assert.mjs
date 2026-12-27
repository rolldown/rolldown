import assert from 'node:assert';
import { modules, negated } from './dist/main';

assert.deepStrictEqual(Object.keys(modules), ['./pages/!a.js']);
assert.deepStrictEqual(Object.keys(negated), ['./pages/b.js']);
