import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
require('./dist/hello.cjs');
const { getNamespace } = require('./dist/cycle.cjs');

const ns = getNamespace();
assert.equal(ns.default(), ns);

const { getReexport } = require('./dist/impl.cjs');
assert.equal(getReexport().default(), 'impl');
