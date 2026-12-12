import assert from 'node:assert/strict';

globalThis.__runs = [];
const mod = await import('./dist/main.js');

// Only the statically re-exported module runs at load time; neither lazy module does.
assert.deepEqual(globalThis.__runs, ['eager_static']);
assert.ok(mod.wasm instanceof WebAssembly.Module);
assert.equal(mod.staticWasm, mod.wasm);
assert.equal(mod.barrelWasm, mod.wasm);
assert.equal(mod.extNs.value, 42);

// Cross-chunk consumer reading a merged external binding must not run `lazy`.
const consumer = await mod.loadConsumer();
assert.deepEqual(globalThis.__runs, ['eager_static']);
assert.equal(consumer.barrelWasm, mod.wasm);

// Loading `lazy2` must run only `lazy2`, not `lazy`.
const lazy2 = mod.loadLazy2();
assert.deepEqual(globalThis.__runs, ['eager_static', 'lazy2']);
assert.equal(lazy2.wasm, mod.wasm);
assert.equal(lazy2.extNs, mod.extNs);

const lazy = mod.loadLazy();
assert.deepEqual(globalThis.__runs, ['eager_static', 'lazy2', 'lazy']);
assert.equal(lazy.wasm, mod.wasm);
assert.equal(lazy.extNs, mod.extNs);
