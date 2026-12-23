import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { loadNamed, loadStar } = require('./dist/main.cjs');

const toString = (value) => Object.prototype.toString.call(value);

const named = await loadNamed();
assert.equal(toString(named), '[object Module]');
assert.deepEqual({ ...named }, { value: 42 });

assert.equal(toString(await loadStar()), '[object Module]');
