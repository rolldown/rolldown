import assert from 'node:assert/strict';

const { viaBoth, viaCycle } = await import('./dist/main.js');

// `version` is a different binding on each path, so it is ambiguous and not exported.
// `name` and `visible` are the same binding on every path.
assert.deepEqual({ ...viaBoth }, { name: 'shared', only: 'shared', visible: 'shared' });

// The same, with modules that also re-export each other: `x` is ambiguous.
assert.deepEqual({ ...viaCycle }, { a: 'a', value: 'value' });
