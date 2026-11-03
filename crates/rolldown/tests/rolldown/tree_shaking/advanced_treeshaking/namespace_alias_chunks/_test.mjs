import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const files = fs.readdirSync(dist).filter((file) => file.endsWith('.js'));

import { ax } from './dist/a.js';
import { b } from './dist/b.js';
assert.deepStrictEqual(ax, { value: 'x' });
assert.deepStrictEqual(b, { value: 'big' });
assert.deepStrictEqual(files.sort(), ['a.js', 'b.js']);
assert.ok(!fs.readFileSync(path.join(dist, 'a.js'), 'utf-8').includes('import'));
