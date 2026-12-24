import assert from 'node:assert/strict';

// `first` imports `page.js` statically, so its code is in a common chunk and the dynamic entry chunk
// of `page.js` only re-exports. `first` also imports `read.js` before `init.js`, so `read.js` has the
// earlier `exec_order`. The dynamic entry chunk must import the chunk of `page.js` first. That chunk
// imports `init.js` before `read.js`.
const { value } = await import('./dist/main.js');
assert.equal(value, 'ready');
