import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const mod = require('./dist/main.js');

assert.equal(mod.default(), 'app');
assert.equal(mod.join, require('node:path').join);
