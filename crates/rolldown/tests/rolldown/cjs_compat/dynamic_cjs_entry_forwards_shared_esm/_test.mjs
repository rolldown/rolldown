import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { load } = require('./dist/entry.js');
const { r } = require('./dist/other.js');
const ns = await load();
assert.equal(ns.default.v, 'v');
assert.equal(ns.default.f(), 'f');
assert.equal(r, 'v');
