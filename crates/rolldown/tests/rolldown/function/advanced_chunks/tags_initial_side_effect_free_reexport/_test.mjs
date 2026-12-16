import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const initial = readFileSync(new URL('./dist/initial.js', import.meta.url), 'utf8');
assert.match(initial, /\/\/ node_modules\/lib-b\/b\.js/);
assert.match(initial, /\/\/ node_modules\/lib-b\/index\.js/);
assert.match(initial, /\/\/ node_modules\/lib-b\/load-b\.js/);

const libB = readFileSync(new URL('./dist/lib-b.js', import.meta.url), 'utf8');
assert.doesNotMatch(libB, /\.\/app\.js/);

await import('./dist/main.js');
