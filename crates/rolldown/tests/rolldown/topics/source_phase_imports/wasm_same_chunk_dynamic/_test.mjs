import assert from 'node:assert/strict';
import { b, early, loadB, loadOther, loadShadowed, wasm } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(await early, wasm);

const [shadowed, loaded] = loadShadowed('shadowed');
assert.equal(shadowed, 'shadowed');
assert.equal(await loaded, wasm);

assert.ok(b instanceof WebAssembly.Module);
const [shadowedB, loadedB] = loadB('shadowed-b');
assert.equal(shadowedB, 'shadowed-b');
assert.equal(await loadedB, b);

const other = await loadOther();
assert.equal(await other.loadShared(), b);
