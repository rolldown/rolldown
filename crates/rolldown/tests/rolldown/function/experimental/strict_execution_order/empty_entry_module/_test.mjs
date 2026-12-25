import assert from 'node:assert';

globalThis.events = [];
const { lazy } = await import('./dist/main.js');
await import('./dist/empty.js');
assert.deepStrictEqual(globalThis.events, ['main']);
assert.deepStrictEqual(Object.keys(await lazy), []);
