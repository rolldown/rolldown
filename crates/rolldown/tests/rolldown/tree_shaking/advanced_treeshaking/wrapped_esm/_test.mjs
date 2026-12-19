import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

globalThis.runs = 0;
const { load } = await import('./dist/main.js');
assert.equal(globalThis.runs, 0);
const first = load();
assert.equal(globalThis.runs, 0);
const ns = await first;
assert.deepEqual(ns.read(), ['Ada', 'short', 'hello', 'from-this', 'from-replacement']);
assert.deepEqual(ns.visible, { a: 1, b: 2 });
assert.equal(ns, await load());
assert.equal(globalThis.runs, 1);
const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /unused-/);
