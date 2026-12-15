import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const mod = require('./dist/main.js');
assert.deepStrictEqual(
  { own: mod.own, a: mod.a, b: mod.b, c: mod.c },
  { own: 1, a: 1, b: 2, c: 3 },
);
