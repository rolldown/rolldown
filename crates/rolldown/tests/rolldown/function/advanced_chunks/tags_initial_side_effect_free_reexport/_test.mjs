import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const initial = readFileSync(new URL('./dist/initial.js', import.meta.url), 'utf8');
assert.ok(
  initial.includes('// node_modules/lib-b/index.js'),
  'lib-b/index.js should be in initial.js',
);

await import('./dist/main.js');
