import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
const ext = { foo: 'foo' };

function check(lib) {
  assert.equal(lib.default(), 'app');
  assert.equal(lib.foo, 'foo');
}

// Global branch, as in a browser: no `require`.
const ctx = { Ext: ext };
ctx.globalThis = ctx;
runInNewContext(code, ctx);
check(ctx.Lib);

if (globalThis.__configName === 'umd') {
  const exports = {};
  runInNewContext(code, {
    exports,
    module: { exports },
    require(id) {
      assert.equal(id, 'ext');
      return ext;
    },
  });
  check(exports);

  let amdDeps;
  const amdExports = {};
  const define = (deps, factory) => {
    amdDeps = [...deps];
    factory(amdExports, ext);
  };
  define.amd = true;
  runInNewContext(code, { define });
  assert.deepEqual(amdDeps, ['exports', 'ext']);
  check(amdExports);
}
