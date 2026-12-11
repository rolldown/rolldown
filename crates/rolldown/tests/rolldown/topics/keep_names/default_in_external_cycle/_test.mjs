import assert from 'node:assert/strict';
import { copyFileSync } from 'node:fs';

copyFileSync(new URL('./early.mjs', import.meta.url), new URL('./dist/early.mjs', import.meta.url));
await import('./dist/main.js');
const { early } = await import('./dist/early.mjs');
assert.deepEqual(early, ['outside', 'function']);
