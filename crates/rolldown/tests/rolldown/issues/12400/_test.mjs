import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

const distDir = path.join(import.meta.dirname, 'dist');
const jsFiles = fs
  .readdirSync(distDir)
  .filter((file) => file.endsWith('.js'))
  .sort();
const chunks = jsFiles.filter((file) => file !== 'rolldown-runtime.js');

assert.equal(chunks.length, 4, `expected only entries and impl chunks, got ${chunks.join(', ')}`);
assert.deepEqual(chunks.slice(0, 3), ['a.js', 'b.js', 'c.js']);
assert.match(
  fs.readFileSync(path.join(distDir, chunks[3]), 'utf8'),
  /globalThis\.__rolldown_issue_12400/,
);

assert.equal((await import('./dist/a.js')).a, 'value');
assert.deepEqual(globalThis.__rolldown_issue_12400_order, ['impl', 'after']);
assert.equal((await import('./dist/b.js')).b, 'value');
assert.equal((await import('./dist/c.js')).c, 'value');
assert.equal(globalThis.__rolldown_issue_12400, 1);
