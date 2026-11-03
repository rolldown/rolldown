import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { a, b, inner, d, reexported, same, kind } from './dist/main.js';
assert.strictEqual(a, 1);
assert.strictEqual(b, 2);
assert.strictEqual(inner, 3);
assert.strictEqual(d, 4);
assert.strictEqual(reexported, 5);
assert.strictEqual(same, true);
assert.strictEqual(kind, 'object');
assert.ok(!output.includes('DEAD_'));
