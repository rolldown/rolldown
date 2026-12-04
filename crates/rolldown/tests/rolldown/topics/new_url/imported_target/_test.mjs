import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { x, xUrl, yUrl, loadY } from './dist/main.js';

assert.equal(x, 'x');
assert.equal((await loadY()).y, 'y');
assert.equal(await readFile(xUrl, 'utf8'), "export const x = 'x';\n");
assert.equal(await readFile(yUrl, 'utf8'), "export const y = 'y';\n");
