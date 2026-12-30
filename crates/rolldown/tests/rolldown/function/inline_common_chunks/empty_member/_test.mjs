import assert from 'node:assert';

globalThis.events = [];
for (const name of ['a', 'b', 'c', 'd']) await import(`./dist/${name}.js`);
assert.deepStrictEqual(globalThis.events, ['shared', 'a 0', 'b 1', 'c', 'd']);
