import assert from 'node:assert/strict';

globalThis.__runs = [];
const mod = await import('./dist/main.js');

// All three wrapped modules statically re-exported through the side-effect-free barrel
// run at load time, while neither lazily required module runs.
assert.deepEqual(globalThis.__runs, ['eager_static', 'eager_ns', 'eager_named']);
assert.ok(mod.wasm instanceof WebAssembly.Module);
assert.equal(mod.staticWasm, mod.wasm);
assert.equal(mod.barrelWasm, mod.wasm);
assert.equal(mod.extNs.value, 42);
assert.equal(mod.eagerNs, mod.extNs);
assert.equal(mod.namedValue, 42);

// Cross-chunk consumer reading a merged external binding must not run `lazy`.
const consumer = await mod.loadConsumer();
assert.deepEqual(globalThis.__runs, ['eager_static', 'eager_ns', 'eager_named']);
assert.equal(consumer.barrelWasm, mod.wasm);

// Loading `lazy2` must run only `lazy2`, not `lazy`.
const lazy2 = mod.loadLazy2();
assert.deepEqual(globalThis.__runs, ['eager_static', 'eager_ns', 'eager_named', 'lazy2']);
assert.equal(lazy2.wasm, mod.wasm);
assert.equal(lazy2.extNs, mod.extNs);

const lazy = mod.loadLazy();
assert.deepEqual(globalThis.__runs, ['eager_static', 'eager_ns', 'eager_named', 'lazy2', 'lazy']);
assert.equal(lazy.wasm, mod.wasm);
assert.equal(lazy.extNs, mod.extNs);
