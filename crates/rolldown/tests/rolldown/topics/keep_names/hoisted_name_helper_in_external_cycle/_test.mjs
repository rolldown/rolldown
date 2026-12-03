import assert from 'node:assert/strict';
import { copyFileSync } from 'node:fs';

copyFileSync(new URL('./early.mjs', import.meta.url), new URL('./dist/early.mjs', import.meta.url));
const { f, g, h } = await import('./dist/main.js');
assert.deepEqual(f(), ['outside', 'user', 'function', 'Capture']);
assert.deepEqual(g(), ['outside', 'function', 'Capture']);
assert.deepEqual(h(), ['outside', 'function', 'Capture']);
