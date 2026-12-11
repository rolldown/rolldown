import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const provider = require('./dist/M.cjs');
const explicitProvider = require('./dist/E.cjs');
const { M, E, getStatic, getDynamic, getDynamicE } = require('./dist/main.cjs');

assert.equal(M[Symbol.toStringTag], 'Module');
assert.equal(E, explicitProvider);
assert.equal(await getDynamicE(), explicitProvider);
assert.equal(M, provider);
assert.equal(getStatic(), provider);
assert.equal(await getDynamic(), provider);
assert.deepEqual(Object.keys(provider), ['make']);
