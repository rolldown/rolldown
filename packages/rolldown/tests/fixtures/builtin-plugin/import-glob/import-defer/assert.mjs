import assert from 'node:assert/strict';
import { eager, lazy, log } from './dist/main.js';

assert.deepStrictEqual(log, []);

const ns = await lazy['./pages/a.js']();
assert.strictEqual(ns, eager['./pages/a.js']);
assert.deepStrictEqual(log, []);

assert.strictEqual(eager['./pages/a.js'].value, 'A');
assert.deepStrictEqual(log, ['a']);
