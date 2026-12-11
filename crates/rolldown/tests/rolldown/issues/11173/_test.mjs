import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
const vueMock = { ref: (v) => v };

if (globalThis.__configName === 'iife') {
  assert.ok(!code.includes('require('), 'IIFE output must not call require()');
  const ctx = { Vue: vueMock };
  ctx.globalThis = ctx;
  runInNewContext(code, ctx);
  assert.deepEqual([...ctx.result], [1, true]);
} else if (globalThis.__configName === 'umd') {
  // Global branch (no require, no define, no exports/module)
  const globalCtx = { Vue: vueMock };
  globalCtx.globalThis = globalCtx;
  runInNewContext(code, globalCtx);
  assert.deepEqual([...globalCtx.result], [1, true]);

  // AMD branch
  const amdResult = { deps: null };
  const amdCtx = {
    define(deps, factory) {
      amdResult.deps = deps;
      factory(vueMock);
    },
  };
  amdCtx.define.amd = true;
  amdCtx.globalThis = amdCtx;
  runInNewContext(code, amdCtx);
  assert.deepEqual([...amdResult.deps], ['vue']);
  assert.deepEqual([...amdCtx.result], [1, true]);

  // CJS branch
  const cjsExports = {};
  const cjsCtx = {
    exports: cjsExports,
    module: { exports: cjsExports },
    require(id) {
      assert.equal(id, 'vue');
      return vueMock;
    },
  };
  cjsCtx.globalThis = cjsCtx;
  runInNewContext(code, cjsCtx);
  assert.deepEqual([...cjsCtx.result], [1, true]);
} else if (globalThis.__configName === 'cjs') {
  const cjsExports = {};
  const cjsCtx = {
    exports: cjsExports,
    module: { exports: cjsExports },
    require(id) {
      assert.equal(id, 'vue');
      return vueMock;
    },
  };
  cjsCtx.globalThis = cjsCtx;
  runInNewContext(code, cjsCtx);
  assert.deepEqual([...cjsCtx.result], [1, true]);
} else if (globalThis.__configName === 'esm') {
  assert.ok(!code.includes('require('), 'ESM output must not call require()');
  assert.ok(code.includes('from "vue"'), 'ESM output should import from vue');
}
