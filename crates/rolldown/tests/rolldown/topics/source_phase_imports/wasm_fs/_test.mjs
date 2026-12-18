import assert from 'node:assert/strict';
import { loadWasm, wasm } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(new WebAssembly.Instance(wasm).exports.add(1, 2), 3);
assert.equal(await loadWasm(), wasm);

// A transient `then` method deleted synchronously after `import.source()` must not be invoked.
let thenInvoked = false;
wasm.then = (resolve) => {
  thenInvoked = true;
  resolve('thenable');
};
const loadedAfterDeletedThen = loadWasm();
delete wasm.then;
assert.equal(await loadedAfterDeletedThen, wasm);
assert.equal(thenInvoked, false);
