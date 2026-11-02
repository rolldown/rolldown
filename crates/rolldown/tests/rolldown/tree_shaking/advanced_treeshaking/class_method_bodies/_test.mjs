import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { Boundary, component, run } from './dist/main.js';
assert.strictEqual(run, 'run');
const boundary = new Boundary();
assert.strictEqual(boundary.anchor, 'anchor');
boundary.anchor = 'value';
assert.strictEqual(Boundary.mode(), 'client');
assert.strictEqual(component(), 'component');
assert.ok(!output.includes('DEAD_'), output);
