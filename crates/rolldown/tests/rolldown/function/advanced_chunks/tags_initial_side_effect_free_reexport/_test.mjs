import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const initial = readFileSync(new URL('./dist/initial.js', import.meta.url), 'utf8');
assert.match(initial, /\/\/ node_modules\/lib-b\/b\.js/);
assert.doesNotMatch(initial, /\/\/ node_modules\/lib-b\/index\.js/);

await import('./dist/main.js');
