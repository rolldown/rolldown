import assert from 'node:assert/strict';

globalThis.__log = [];
globalThis.__loads = {};
const e1 = await import('./dist/e1.js');

assert.deepEqual(globalThis.__log, ['m5', 'c9']);
assert.equal(e1.v, 'e1(m3(m5(),m6(m7(),c9())))');

globalThis.__log = [];
globalThis.__loads = {};
const e2 = await import('./dist/e2.js');

assert.deepEqual(globalThis.__log, []);
assert.equal(e2.v, 'e2(m3(m5(),m6(m7(),c9())))');
