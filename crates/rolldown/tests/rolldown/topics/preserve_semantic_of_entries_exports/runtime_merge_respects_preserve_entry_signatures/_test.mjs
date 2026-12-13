const require = (await import('node:module')).createRequire(import.meta.url);
const assert = require('node:assert');

// Variants cover strict/allow-extension in both wrap-all and on-demand modes.
const variant = globalThis.__configName;

const lib = require('./dist/lib.js');
assert.strictEqual(lib.foo, 'foo_value');
assert.strictEqual(lib.bar, 42);

const main = require('./dist/main.js');
assert.strictEqual(main.foo, 'foo_value');
assert.strictEqual(main.bar, 42);

const runtimeHelpers = ['__esmMin', '__esm', '__toESM', '__commonJSMin'];

// Entry chunks in CJS multi-consumer builds never host the runtime for other consumers, so none of
// the variants leak runtime helpers onto `lib`'s public exports.
for (const leaked of runtimeHelpers) {
  assert.ok(
    !(leaked in lib),
    `${variant}: lib signature leaked "${leaked}"; exports were ${JSON.stringify(Object.keys(lib))}`,
  );
}
