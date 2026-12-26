import assert from 'node:assert/strict';

// `b` must load `init.js` before `read.js` both when tree shaking removes `barrel` and when
// `b` imports `read.js` directly for its binding and through the kept `barrel` chunk (#12162).
const { result } = await import('./dist/b.js');
assert.equal(result, 'ready');
