import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { main, methods, nested, top, vars } from './dist/main.js';
assert.strictEqual(top(), 1);
assert.strictEqual(main(), 1);
assert.strictEqual(methods(), 1);
assert.strictEqual(nested(), 1);
assert.strictEqual(vars(), 1);
assert.deepStrictEqual(globalThis.log, []);
assert.ok(!output.includes('DEAD_'), output);
