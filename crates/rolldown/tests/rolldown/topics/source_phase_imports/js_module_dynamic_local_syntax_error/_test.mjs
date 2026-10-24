import assert from 'node:assert/strict';
import { load, loadNextToClass, loadWithParam, LocalError, OtherError } from './dist/main.js';

await assert.rejects(load(), SyntaxError);
await assert.rejects(
  loadWithParam(function ShadowError() {}),
  SyntaxError,
);
await assert.rejects(loadNextToClass(), SyntaxError);
// The local classes stay what the input declares.
assert.notEqual(LocalError, SyntaxError);
assert.notEqual(OtherError, SyntaxError);
assert.notEqual(LocalError, OtherError);
assert.equal(globalThis.depEvaluated, undefined);
