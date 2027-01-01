import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { main, write } from './dist/main.js';
assert.strictEqual(main(), 1);
const root = { target: {} };
root.n = root;
write(root);
assert.strictEqual(root.target.value, 1);
assert.ok(!output.includes('DEAD_'), output);
