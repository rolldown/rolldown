import assert from 'node:assert/strict';
import * as foo from './foo.json' with { type: 'json' };
import * as legacy from './foo.json';
import picked from './picked.json' with { type: 'json' };
import arr from './arr.json' with { type: 'json' };
import shared from './shared.json' with { type: 'json' };
import * as reexported from './barrel.js';
import barrelNs from './barrel_ns.js';

// Spec JSON module (`with { type: 'json' }`): only `default` export exists.
assert.deepEqual(Object.keys(foo), ['default']);
assert.equal('foo' in foo, false);
assert.equal('default' in foo, true);
assert.equal(foo.foo, undefined);
assert.deepEqual(foo.default, { foo: 'bar' });

// Control: bare `.json` import keeps legacy named exports.
assert.deepEqual(Object.keys(legacy).sort(), ['default', 'foo']);
assert.equal(legacy.foo, 'bar');
assert.deepEqual(legacy.default, { foo: 'bar' });

// Default-import property tree-shaking still works for `with { type: 'json' }`, including `"default"`.
assert.equal(picked.used, 'ok');
assert.equal(picked.default, 'inner-default');

// Non-object JSON with `with { type: 'json' }` does not treat `.default` as the default export.
assert.equal(arr[0], 1);
assert.equal(arr.default, undefined);

// `export *` skips `default`, so re-exporting a spec JSON module exports nothing.
assert.deepEqual(Object.keys(reexported), []);

// `export * as default` preserves the JSON module namespace rather than unwrapping its object keys.
assert.deepEqual(barrelNs.default, { default: 1, foo: 2 });
assert.equal(barrelNs.default.default, 1);
assert.equal(barrelNs.foo, undefined);

// Dynamic import with `{ type: 'json' }` exposes only `default`.
const dyn = await import('./dyn.json', { with: { type: 'json' } });
assert.deepEqual(Object.keys(dyn), ['default']);
assert.deepEqual(dyn.default, { a: 1 });

// Static property read + dynamic namespace read of the same JSON module must not leak private
// bindings (e.g. `_default`) into the dynamic namespace under `preserveModules` or code splitting.
const sharedNs = await import('./shared.json', { with: { type: 'json' } });
assert.equal(shared.default, 1);
assert.deepEqual(Object.keys(sharedNs), ['default']);
assert.equal(sharedNs.default, shared);
