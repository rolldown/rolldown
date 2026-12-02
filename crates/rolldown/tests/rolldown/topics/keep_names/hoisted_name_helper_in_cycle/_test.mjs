import assert from 'node:assert/strict';
import { copyFileSync } from 'node:fs';

copyFileSync(new URL('./early.mjs', import.meta.url), new URL('./dist/early.mjs', import.meta.url));
const { f } = await import('./dist/main.js');
assert.deepEqual(f(), ['outside', 'function']);
