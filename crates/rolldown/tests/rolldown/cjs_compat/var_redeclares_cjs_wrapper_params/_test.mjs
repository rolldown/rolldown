import { strict as assert } from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { results } =
  globalThis.__configName === 'cjs'
    ? require('./dist/main.js')
    : await import('./dist/main.js');

assert.equal(results.add, require('./exports_fallback.cjs').add(1, 2));
assert.equal(results.mul, require('./module_fallback.cjs').mul(3, 4));
assert.equal(results.depValue, require('./require_fallback.cjs').depValue);
assert.equal(results.requireIfDep, require('./require_if.cjs').dep);
assert.equal(results.ok, require('./exports_no_init.cjs').ok);
assert.deepEqual(results.overwriteKeys, Object.keys(require('./exports_overwrite.cjs')));
assert.equal(results.ifOk, require('./exports_if.cjs').ok);
assert.equal(results.typeofOk, require('./exports_typeof.cjs').ok);
assert.equal(results.cjsPkgIfOk, require('./cjs_pkg/exports_if.js').ok);
assert.equal(results.condOk, require('./cjs_conditional.cjs').condOk);
assert.equal(results.esmA, 1);
assert.equal(results.esmLocalExports, true);
