import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { main } from './dist/main.js';
import { result } from './dist/another.js';
assert.strictEqual(main(), 1);
assert.strictEqual(result, false);
assert.deepStrictEqual(globalThis.log, []);
assert.ok(!output.includes('DEAD_'), output);
