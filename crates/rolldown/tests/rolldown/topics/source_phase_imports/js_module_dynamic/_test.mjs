import assert from 'node:assert/strict';
import { load } from './dist/main.js';

// A JavaScript module has no source representation, so the promise rejects with a SyntaxError,
// and the module never runs.
await assert.rejects(load(), SyntaxError);
assert.equal(globalThis.depEvaluated, undefined);
