import assert from 'node:assert';
import {
  computedKey,
  extraDefault,
  extraPattern,
  generator,
  getKeyReads,
  nestedDefaultKey,
  nestedPattern,
  redeclared,
  throwing,
  throwingDefault,
  throwingWithOnRejected,
  withOnRejected,
} from './dist/main';

globalThis.__preloadErrors = [];
assert.strictEqual(await withOnRejected(), 'foo');
assert.strictEqual(await redeclared(), 'value');
assert.strictEqual((await generator()).next().value, 'value');
assert.strictEqual(await nestedDefaultKey(), 'title');
assert.strictEqual(await computedKey(), 'value');
assert.strictEqual(getKeyReads(), 1);
// An error thrown by user code is not a preload error, and `onRejected` does not see it.
await assert.rejects(throwing(), { message: 'bar' });
await assert.rejects(throwingWithOnRejected(), { message: 'bar' });
await assert.rejects(extraDefault(), { message: 'default' });
await assert.rejects(extraPattern(), TypeError);
await assert.rejects(nestedPattern(), TypeError);
await assert.rejects(throwingDefault(), { message: 'default' });
assert.deepStrictEqual(globalThis.__preloadErrors, []);

// `onRejected` sees a failed preload.
globalThis.__failPreload = true;
assert.strictEqual(await withOnRejected(), 'fallback');
globalThis.__failPreload = false;

// A prevented preload error stays silent.
globalThis.__preventPreloadError = true;
assert.strictEqual(await throwing(), undefined);
assert.strictEqual(await withOnRejected(), undefined);
globalThis.__preventPreloadError = false;
