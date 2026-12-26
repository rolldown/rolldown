import assert from 'node:assert/strict';
import { ns } from './dist/entry.js';

assert.equal(typeof ns, 'object');
assert.equal(ns.foo, 'before');
assert.equal(ns.then, 0);
