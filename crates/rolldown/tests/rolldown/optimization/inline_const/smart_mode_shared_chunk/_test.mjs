import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { a, fromNamespace } from './dist/a.js';
import { readWithEffect } from './dist/effect-entry.js';

const entry = readFileSync(new URL('./dist/a.js', import.meta.url), 'utf8');
if (globalThis.__configName === 'strict-execution-order') {
  assert.doesNotMatch(entry, /constants/);
} else {
  assert.doesNotMatch(entry, /^import\b/m);
}
const effectEntry = readFileSync(new URL('./dist/effect-entry.js', import.meta.url), 'utf8');
assert.doesNotMatch(effectEntry, /\bEFFECT_VALUE\b/);
assert.equal(a(true), 'some-long-string');
assert.equal(fromNamespace(true), 'some-long-string');
assert.equal(readWithEffect(true), 'another-long-string');
if (globalThis.__configName !== 'no-module-side-effects') {
  assert.equal(globalThis.effectfulConstantLoaded, true);
}

const { b, liveEffectValue } = await import('./dist/b.js');
assert.equal(b(false), 'some-long-string');
assert.equal(liveEffectValue(), 'another-long-string');
