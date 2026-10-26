import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { main, nested, patterns } from './dist/main.js';
assert.strictEqual(main(), 1);
assert.strictEqual(patterns(), 1);
assert.strictEqual(nested(true), 1);
assert.strictEqual(nested(0), 2);
assert.strictEqual(nested(false), 3);
assert.ok(!output.includes('DEAD_'), output);
assert.ok(!output.includes('getLocale'), output);
