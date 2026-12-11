import assert from 'node:assert/strict';
import {
  b,
  cyclicResult,
  cyclicStatic,
  early,
  loadB,
  loadOther,
  loadShadowed,
  wasm,
} from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(await early, wasm);
assert.equal(cyclicStatic, wasm);
assert.equal(await cyclicResult, wasm);

const [shadowed, loaded] = loadShadowed('shadowed');
assert.equal(shadowed, 'shadowed');
assert.equal(await loaded, wasm);

assert.ok(b instanceof WebAssembly.Module);
assert.equal(await loadB(), b);

// A transient `then` method deleted synchronously after `import.source()` must not be invoked.
let thenInvoked = false;
b.then = (resolve) => {
  thenInvoked = true;
  resolve('thenable');
};
const loadedAfterDeletedThen = loadB();
delete b.then;
assert.equal(await loadedAfterDeletedThen, b);
assert.equal(thenInvoked, false);

const other = await loadOther();
assert.equal(await other.loadShared(), b);
