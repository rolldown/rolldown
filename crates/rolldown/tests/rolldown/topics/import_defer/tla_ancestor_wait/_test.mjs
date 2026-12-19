import assert from 'node:assert';
import { log } from './dist/main.js';

// Start `i.js` while `a.js` waits, as in native ESM.
// `main.js` waits for `a.js` in its import list, so `main.js` is still evaluating when `i.js` reads `d.js`.
// The read throws `TypeError`, and the build does not deadlock.
assert.deepStrictEqual(log, ['a start', 'i', 'i reads d: TypeError', 'a end', 'main']);
