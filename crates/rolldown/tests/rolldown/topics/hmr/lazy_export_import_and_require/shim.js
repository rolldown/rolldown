import assert from 'node:assert';
import list from './list.json';

assert.deepStrictEqual(list, ['a']);
assert.deepStrictEqual(require('./list.json'), ['a']);
