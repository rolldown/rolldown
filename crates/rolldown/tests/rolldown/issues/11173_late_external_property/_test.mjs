import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');

if (globalThis.__configName === 'umd') {
  // CJS branch
  const vueCjs = {};
  const cjsExports = {};
  const cjsCtx = {
    exports: cjsExports,
    module: { exports: cjsExports },
    require(id) {
      assert.equal(id, 'vue');
      return vueCjs;
    },
  };
  cjsCtx.globalThis = cjsCtx;
  runInNewContext(code, cjsCtx);
  assert.equal(cjsCtx.result, 42);

  // Global branch
  const vueGlobal = {};
  const globalCtx = { Vue: vueGlobal };
  globalCtx.globalThis = globalCtx;
  runInNewContext(code, globalCtx);
  assert.equal(globalCtx.result, 42);

  // AMD branch
  const vueAmd = {};
  const amdResult = { deps: null };
  const amdCtx = {
    define(deps, factory) {
      amdResult.deps = deps;
      factory(vueAmd);
    },
  };
  amdCtx.define.amd = true;
  amdCtx.globalThis = amdCtx;
  runInNewContext(code, amdCtx);
  assert.deepEqual([...amdResult.deps], ['vue']);
  assert.equal(amdCtx.result, 42);
} else if (globalThis.__configName === 'iife') {
  assert.ok(!code.includes('require('), 'IIFE output must not call require()');
  const vueGlobal = {};
  const ctx = { Vue: vueGlobal };
  ctx.globalThis = ctx;
  runInNewContext(code, ctx);
  assert.equal(ctx.result, 42);
} else if (globalThis.__configName === 'cjs') {
  const vueCjs = {};
  const cjsExports = {};
  const cjsCtx = {
    exports: cjsExports,
    module: { exports: cjsExports },
    require(id) {
      assert.equal(id, 'vue');
      return vueCjs;
    },
  };
  cjsCtx.globalThis = cjsCtx;
  runInNewContext(code, cjsCtx);
  assert.equal(cjsCtx.result, 42);
}
