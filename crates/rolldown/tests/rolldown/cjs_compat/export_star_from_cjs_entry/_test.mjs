import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { star, loadLazyStar, loadLazy } = require('./dist/main.js');

assert.equal(star.value, 'lib');
assert.equal((await loadLazyStar()).self.value, 'lazy');
assert.equal((await loadLazy()).default.value, 'lazy');
