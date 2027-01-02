import assert from 'node:assert/strict';

// The group takes `entry.js`, so the entry chunk only re-exports. `entry.js` does not use the binding
// of the side-effect-free `pure` package, so the chunk of `entry.js` does not load the `pure` chunk.
// In the source, `pure` runs before `entry.js`, so the entry chunk must import the `pure` chunk first.
const { entryRan } = await import('./dist/entry.js');
assert.equal(entryRan, false);
