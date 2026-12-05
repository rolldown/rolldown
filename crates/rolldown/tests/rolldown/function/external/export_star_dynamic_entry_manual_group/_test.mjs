import assert from 'node:assert';
import { load, s } from './dist/main.js';

assert.strictEqual(s, 1);
const ns = await load();
assert.strictEqual(ns.own, 1);
assert.strictEqual(ns.x, 1);
