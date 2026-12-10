import assert from 'node:assert';

globalThis.order = [];
await import('./dist/e1.js');
assert.strictEqual(globalThis.order.indexOf('ext0') < globalThis.order.indexOf('ext1'), true);
assert.strictEqual(globalThis.nsKeys, 'e0,v2');
