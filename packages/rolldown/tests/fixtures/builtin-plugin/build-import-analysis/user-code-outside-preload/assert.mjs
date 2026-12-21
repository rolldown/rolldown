import assert from 'node:assert';
import {
  computedKey,
  getKeyReads,
  nestedPattern,
  redeclared,
  throwing,
  throwingDefault,
  withOnRejected,
} from './dist/main';

globalThis.__preloadErrors = [];
assert.strictEqual(await withOnRejected(), 'foo');
assert.strictEqual(await redeclared(), 'value');
assert.strictEqual(await computedKey(), 'value');
assert.strictEqual(getKeyReads(), 1);
// An error thrown by user code is not a preload error, and `onRejected` does not see it.
await assert.rejects(throwing(), { message: 'bar' });
await assert.rejects(nestedPattern(), TypeError);
await assert.rejects(throwingDefault(), { message: 'default' });
assert.deepStrictEqual(globalThis.__preloadErrors, []);

// `onRejected` sees a failed preload.
globalThis.__failPreload = true;
assert.strictEqual(await withOnRejected(), 'fallback');
globalThis.__failPreload = false;
