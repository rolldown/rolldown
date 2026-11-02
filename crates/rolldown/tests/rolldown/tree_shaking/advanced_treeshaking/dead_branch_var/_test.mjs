import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { component, early, if_block, render } from './dist/main.js';
assert.strictEqual(if_block(), 'if_block');
assert.strictEqual(component(), 'component');
assert.strictEqual(early(), 'early');
assert.strictEqual(render(), 'render');
assert.ok(!output.includes('DEAD_'), output);
