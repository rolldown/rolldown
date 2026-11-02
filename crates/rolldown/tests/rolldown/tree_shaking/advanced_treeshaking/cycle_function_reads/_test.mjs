import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { enabled_handler, first, mode_label, reads, register } from './dist/main.js';
assert.strictEqual(first, 'first');
assert.strictEqual(reads, 0);
assert.strictEqual(mode_label(), 'runes');
assert.strictEqual(enabled_handler(), 'handler');
assert.strictEqual(register(), 'runes');
assert.ok(!output.includes('DEAD_'), output);
