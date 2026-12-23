import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import a from './lib/a.cjs';
import { x } from './barrel.mjs';
import './y.mjs';
import { url } from './lib/a.require.mjs';

assert.equal(x, 'y');
assert.equal(url, new URL('./lib/a.require.js', import.meta.url).href);
assert.equal(globalThis.loaded, a);
const b = a.b();
assert.equal(b.a(), a);
const dir = join(import.meta.dirname, 'lib');
assert.equal(b.dir, dir);
assert.equal(b.file, join(dir, 'b.js'));
writeFileSync(join(dir, 'data.json'), '42');
assert.equal(b.read('data.json'), 42);
