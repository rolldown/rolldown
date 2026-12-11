import assert from 'node:assert';

globalThis.events = [];

await import('./dist/main.js');

assert.deepStrictEqual(globalThis.events, ['b start', 'a', 'b got:d', 'main:b']);
