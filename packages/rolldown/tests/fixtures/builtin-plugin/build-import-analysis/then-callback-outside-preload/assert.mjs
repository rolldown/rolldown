import assert from 'node:assert';
import { redeclared, throwing, withOnRejected } from './dist/main';

globalThis.__preloadErrors = [];
assert.strictEqual(await withOnRejected(), 'foo');
assert.strictEqual(await redeclared(), 'value');
// An error thrown by the callback is not a preload error.
await assert.rejects(throwing(), { message: 'bar' });
assert.deepStrictEqual(globalThis.__preloadErrors, []);

// `onRejected` sees a failed preload.
globalThis.__failPreload = true;
assert.strictEqual(await withOnRejected(), 'fallback');
globalThis.__failPreload = false;
