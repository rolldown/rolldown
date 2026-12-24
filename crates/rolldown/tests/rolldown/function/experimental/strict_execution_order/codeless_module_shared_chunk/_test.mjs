import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';
import { load } from './dist/main.js';

globalThis.__events = [];
assert.strictEqual((await load('a')).a(), 'a');
assert.strictEqual((await load('b')).b(), 'b');
assert.deepStrictEqual(globalThis.__events, ['a', 'b']);

const dist = path.join(import.meta.dirname, 'dist');
assert.strictEqual(fs.readFileSync(path.join(dist, 'empty.js'), 'utf8').trim(), '');
for (const file of ['a.js', 'b.js']) {
  assert.match(fs.readFileSync(path.join(dist, file), 'utf8'), /import "\.\/empty\.js";/);
}
