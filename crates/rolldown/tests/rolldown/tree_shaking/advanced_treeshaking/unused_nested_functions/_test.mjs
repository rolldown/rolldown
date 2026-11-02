import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

import { chain, component, render } from './dist/main.js';
assert.strictEqual(component(), 'component');
assert.strictEqual(globalThis.mounted, true);
assert.strictEqual(render(0), 'render');
assert.strictEqual(chain(), 'chain');
assert.ok(!output.includes('DEAD_'), output);
