import assert from 'node:assert';

globalThis.log = [];
const { read } = await import('./dist/main.js');
// `b.js` starts `a.js`, then `w.js` while `a.js` is suspended.
assert.deepStrictEqual(globalThis.log, ['a-start', 'w', 'a', 'b']);
assert.strictEqual(read(), 'a');
