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
assert.deepStrictEqual(main(), [false, false, false, true, true, false]);
assert.ok(!output.includes('DEAD_'), output);
assert.ok(!output.includes('typeof'), output);
assert.deepStrictEqual(globalThis.log, [1, 2]);
