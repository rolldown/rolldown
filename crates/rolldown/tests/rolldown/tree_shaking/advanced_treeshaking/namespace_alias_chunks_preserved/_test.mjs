import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
// A getter that reads a binding that its chunk does not declare or import throws.
for (const file of fs.readdirSync(dist).filter((file) => file.endsWith('.js'))) {
  const chunk = await import(path.join(dist, file));
  for (const value of Object.values(chunk)) {
    if (value && typeof value === 'object') {
      for (const key of Object.keys(value)) value[key];
    }
  }
}

import { ax } from './dist/a.js';
import * as e from './dist/e.js';
assert.deepStrictEqual(ax, { value: 'x' });
assert.deepStrictEqual({ ...e }, { big: { value: 'big' }, x: { value: 'x' } });
