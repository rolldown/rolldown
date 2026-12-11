import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
const vueMock = { ref: (v) => v, computed: (v) => v * 2 };
const lodashMock = { debounce: (v) => v * 3 };
const makeLocal = (name) => `local-${name}`;

if (globalThis.__configName === 'iife') {
  assert.ok(!code.includes('require('), 'IIFE output must not call require()');
  const ctx = { Vue: vueMock, _: lodashMock, makeLocal };
  ctx.globalThis = ctx;
  runInNewContext(code, ctx);
  assert.deepEqual(
    [...ctx.result],
    [1, 4, 9, 'local-vue', 'local-lodash', 'local-vue:local-lodash', true],
  );
} else if (globalThis.__configName === 'umd') {
  const globalCtx = { Vue: vueMock, _: lodashMock, makeLocal };
  globalCtx.globalThis = globalCtx;
  runInNewContext(code, globalCtx);
  assert.deepEqual(
    [...globalCtx.result],
    [1, 4, 9, 'local-vue', 'local-lodash', 'local-vue:local-lodash', true],
  );

  const amdResult = { deps: null };
  const amdCtx = {
    makeLocal,
    define(deps, factory) {
      amdResult.deps = deps;
      factory(vueMock, lodashMock);
    },
  };
  amdCtx.define.amd = true;
  amdCtx.globalThis = amdCtx;
  runInNewContext(code, amdCtx);
  assert.deepEqual([...amdResult.deps], ['vue', 'lodash-es']);
  assert.deepEqual(
    [...amdCtx.result],
    [1, 4, 9, 'local-vue', 'local-lodash', 'local-vue:local-lodash', true],
  );

  const cjsExports = {};
  const required = [];
  const cjsCtx = {
    makeLocal,
    exports: cjsExports,
    module: { exports: cjsExports },
    require(id) {
      required.push(id);
      if (id === 'vue') return vueMock;
      if (id === 'lodash-es') return lodashMock;
      throw new Error(`Unexpected require: ${id}`);
    },
  };
  cjsCtx.globalThis = cjsCtx;
  runInNewContext(code, cjsCtx);
  assert.deepEqual(required, ['vue', 'lodash-es']);
  assert.deepEqual(
    [...cjsCtx.result],
    [1, 4, 9, 'local-vue', 'local-lodash', 'local-vue:local-lodash', true],
  );
}
