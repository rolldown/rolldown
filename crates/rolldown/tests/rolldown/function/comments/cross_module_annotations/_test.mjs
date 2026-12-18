import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

globalThis.calls = [];
await import('./dist/main.js');
assert.deepEqual(globalThis.calls, ['after pure', 'after no side effects', 'eval', 'after eval']);

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /__(?:PURE|NO_SIDE_EFFECTS)__/);
