import assert from 'node:assert/strict';

// `barrel.js` re-exports `snapshot` from `pure.js` and mutates `state.js`, but the emitted
// `barrel.js` chunk does not import `pure.js`. Ranking `pure.js` after `barrel.js` would run
// `mutate()` before `pure.js` captures `snapshot`.
const { run } = await import('./dist/entry.js');
assert.equal(run(), 'initial');
