# Calls to named CommonJS imports

When `import { f } from './lib.cjs'` becomes a property read, `f()` normally becomes `(0, import_lib.f)()`. The comma keeps the call unbound. Calling `import_lib.f()` instead saves four minified bytes but passes the import object as `this`. The shorter form still reads the property at the call site, so it needs no extra binding or early property read. See [#12296](https://github.com/rolldown/rolldown/issues/12296).

The general CommonJS rule requires two checks before the finalizer can drop the comma.

1. **The assigned function cannot observe the receiver.** The scanner recognizes unconditional `exports.f = function …`, arrow functions and references to local functions. It checks local bindings after the scan so a hoisted declaration can follow the assignment. It checks stable local functions and inline functions by the same rules. The scanner permits static property reads on top-level `this` and truthiness checks such as `this && this.__awaiter`. Other uses of top-level `this` prevent the optimization. So do direct `eval`, a reference to `module`, a prototype change or a reference to `exports` outside the recorded static writes. The module view retains only names assigned once.
2. **No other module can replace that property.** In `update_cjs_module_meta`, entry points, default and namespace imports, dynamic imports and ordinary `require()` calls expose the object. A file consisting solely of `module.exports = require('./impl')` forwards the same object. Exposure follows these links to the defining module, including when one path imports the implementation directly. This is why the linker checks the owner of the resolved export. Conditional or modified re-exports use the ordinary `require()` rule. Preserved modules and HMR keep the guard.

In a non-strict CommonJS wrapper, an Annex B block function can overwrite a same-named top-level `var` or function. The block has its own symbol, so the outer binding has no write reference for that assignment. The scanner invalidates `NeverReadsThis` for these bindings after visiting all declarations, even when the source has a `'use strict'` directive that the wrapper may omit.

On an export symbol, `CjsFunctionNeverReadsThis` records the scanner's proof that the assigned function never reads its receiver. On a named import, the same flag permits a member call. The linker waits until it resolves namespace calls through barrels before marking imports. For example, `api.setLogger(fn)` can replace `this.log` on the exports object. A later named call to `log()` must stay unbound even if the original function ignores `this`. The finalizer reads the flag before following the namespace alias. Ordinary calls, optional calls and tagged templates use the same rule. [Inline common chunk bridges](../../inline-common-chunks/implementation.md) retain their own guard.

## Tree shaking methods on the exports object

In `exports.get = get`, a read of `this._cfg` makes the assignment depend on `exports._cfg`. Calls such as `this.getConfig()` follow the same rule transitively, including cycles. A local `exports.log()` or `module.exports.log()` can call a replacement installed by `this.log = fn`. A method whose key contains a lone surrogate has no UTF-8 export symbol, but its body can still access other exports through `this`. A prototype write can keep the declaration alive even if the export is unused.

In `exports.parse = exports.decode = decode`, both assignments return the same function. The scanner follows simple assignments to the final value. This lets the tree shaker drop unrelated exports even when a default import calls `lib.parse()`.

Top-level `this` refers to the initial exports object. In a TypeScript helper such as `this && this.__awaiter`, the left operand only tests the object for truthiness. The right operand still reads `__awaiter`. That lookup keeps its own dependency even when the linker can omit receiver dependencies for exported functions. Passing `this` to a UMD wrapper can expose every export.

An accessor installed by `Object.defineProperty(exports, 'cfg', …)` can also receive that object. The scanner attaches the accessor's dependencies to the statement that installs it. For example, if the getter calls `this.make()`, that statement keeps `exports.make`. A descriptor with `__proto__: null` cannot inherit accessors. An explicit `set: undefined` supplies no setter unless a local binding shadows `undefined`.

A discarded data descriptor such as `Object.defineProperty(exports, 'version', { value: readVersion() })` can defer receiver dependencies. Reading the property alone cannot call its value. An accessor can run on a read or write, so it needs its dependencies immediately.

Each `this` belongs to the nearest ordinary function. Arrows inherit the receiver. Nested methods have their own receiver, even in a shared statement. A conditional assignment does not prove which function a named import calls.

A native class requires `new`. Only its definition can capture the outer receiver, for example in `extends this.Base` or a computed key. Binary expressions, calls to the global `Symbol` or `Symbol.for`, and conditionals with two non-callable results also cannot receive a method call. A `with` object can shadow a global such as `Symbol`, so the scanner skips that shortcut inside `with`. In `if (c) exports.h = h`, the scanner can still follow a stable local function for receiver dependencies.

If a module only assigns to static export names, the scanner defers dependencies through `this` until the linker knows the callers. This includes unknown export values that might be functions. A discarded `Object.defineProperty(exports, '__esModule', { value: true })` counts as a static write. Using the result can expose the exports object because `Object.defineProperty` returns its target.

With only named imports, `get()` is unbound and `new Server(1)` writes to the instance. Neither needs sibling exports. This also holds for named imports through `export *`. A namespace call such as `barrel.get()` can become `import_lib.get()`, so the linker follows star exports and direct CommonJS forwarders when the namespace escapes. See [#12484](https://github.com/rolldown/rolldown/issues/12484).

When the exports object can be the receiver, a dynamic read keeps all exports but allows inlining. A write to a known field prevents [constant inlining](../../inline-const/design.md) for that property. Dynamic writes, escaping receivers, unknown values and calls to missing or replaced methods invalidate all constants.

The writer and caller of `lib.hook` can be in different files. Match them by the original export symbol, including through `export { default as lib }`. For a computed call to a new property, follow direct CommonJS forwarders to match the object. An installer that sets `this.hook = fn` needs sibling exports only if the installer survives. Attaching that dependency to the call would keep unused installers.

A stable function that ignores `this` needs no sibling exports. This includes known global console methods bound to `console`. Custom properties can supply their own `bind`. An arrow can capture an enclosing receiver, including the object returned by `super()`. Even without an explicit `this`, `super.getConfig()` uses that receiver. See the [replacement](../../../crates/rolldown/tests/rolldown/tree_shaking/commonjs_receiver_updates/) and [re-export](../../../crates/rolldown/tests/rolldown/tree_shaking/commonjs_receiver_imports/) cases.

## React package calls

In regular bundling, the linker allows member calls on named imports of bundled CommonJS modules whose resolved package manifest, package-relative entry path, and original imported name match an audited public API of `react`, `react-dom` or `react-compiler-runtime`. Checking the original imported name prevents aliases from bypassing the allowlist. Both preserved modules and Rolldown's dev and HMR mode keep the original call form. See the [linker rule](../../../crates/rolldown/src/stages/link_stage/bind_imports_and_exports.rs) and the [React fixture](../../../crates/rolldown/tests/rolldown/issues/12296_react/).

React's module shapes defeat both general checks in practice. `react-dom` loads `react` via `require('react')`, and real React ecosystems expose `react` through dynamic lookups (`React[" useId ".trim().toString()]`), namespace clones (`{ ...React }`), Babel interop helpers, and React 18 fallback properties. Development builds assign exports inside an immediately invoked function and reference `module`, and an unreplaced `NODE_ENV` leaves conditional forwarding to the production or development entry.

The unbound call supplies `undefined` as its receiver. A member call supplies the import object: the exports object, or Rolldown's interop copy of it when the same importer also uses a default or namespace import. Rollup with `@rollup/plugin-commonjs` and Vite 7 production builds also call these functions as members of the exports object. A replacement for a React export sees the same receiver when called through the import object.

Using an explicit `(package, entry path, export name)` allowlist rather than a denylist keeps the general CommonJS rules for everything outside audited public React functions:

- `default` follows the general interop rules for a CommonJS module's default value.
- `Component` and `PureComponent` write fields on `this`. A member call would write those fields to the import object when the constructor is called as an ordinary function.
- Inherited `Object.prototype` properties (`toString`, `hasOwnProperty`, etc.) and unknown export names keep the unbound guard so they do not bind `this` to the exports object.
- Unaudited subpaths such as `react-dom/test-utils` (`mockComponent` returns `this`) and legacy internal files such as React DOM 15's `react-dom/lib/SyntheticEvent.js` (`augmentClass` reads `this`) stay on the general rules.

Externalized React retains the call guard in CJS and IIFE output. Imports through ESM `export *` barrels or third-party CommonJS forwarders use the general rule, as do virtual modules or modules whose resolve result has no package manifest. The rule trusts the resolved package manifest and package-relative entry path, so a module whose manifest and entry path match one of these packages is treated as React.

## Calls through a default import

The [runtime helper](../../../crates/rolldown/src/runtime/runtime-base.js) uses `exports.default` only when the module sets `__esModule`, owns a default property and the importer uses non-Node interop. A barrel keeps its own interop mode when it re-exports the default or namespace. Thus `ns.default` from a `.mjs` barrel refers to the whole exports object even in a `.js` consumer.

A separate default object can have a property with the same name as a named export. With `exports.default = { x: 42 }` and `exports.x = 1`, the default import reads 42. Keep the default assignment and its dependencies. If the marker or default is conditional, resolve the access at runtime. See the [namespace marker cases](../../../crates/rolldown/tests/rolldown/tree_shaking/commonjs_namespace_markers/).

Rolldown emits single or combined [namespace markers](../../../crates/rolldown/src/utils/chunk/namespace_marker.rs). Accept `true` or `!0` for `__esModule` and a string or substitution-free template with the value `Module` for `Symbol.toStringTag`. A shadowed global, extra descriptor or use of the returned object can expose string exports.

Recognizing a `Symbol.toStringTag` header allows tree shaking even when Rolldown emits a getter for an external re-export. If the scanner cannot prove that the default is separate, keep the default lookup at runtime. Otherwise, removing `exports.default` can redirect a call such as `lib.get()` to the named export.

A Node importer can change `__esModule` or delete `default` before another import runs. A direct CommonJS forwarder passes on the same object. Invalidate constants on the module that owns the default and keep its namespace. See the [interop mutation cases](../../../crates/rolldown/tests/rolldown/tree_shaking/commonjs_interop_mutations/).

When the default represents the exports object, Rolldown reads a statically known export from its interop copy, so `lib.foo` becomes `import_lib.foo`, provided the scanner proved the property is unconditionally defined on `module.exports` during initialization (`CjsDefinedOnInit`), reached directly or through a pure `DirectCjsReexport` chain, not exposed to a non-static consumer (`require()`, `import()`, external entry, `preserveModules`, or dev mode) that could delete it before `__toESM` runs, and not deleted or mutated/escaped by a static ESM consumer when multiple `__toESM` snapshots can observe the same exports owner. Properties assigned conditionally, inside functions, after a top-level `return`, deleted or overwritten dynamically during initialization keep `.default`, because `__toESM` snapshots own properties only once after module evaluation. A call such as `lib.foo()` or `ns.default.foo()` keeps `.default` instead, so `foo` gets the default value as its receiver, as in esbuild's output. This adds eight bytes to each such call. The audited React exports above skip `.default` in the same modes, so `React.useState()` stays `import_react.useState()`. An export inlined as a constant replaces the whole access (`lib.foo?.()` becomes `null?.()`), because a constant is never a function. See [#12436](https://github.com/rolldown/rolldown/issues/12436), the [fixture](../../../crates/rolldown/tests/rolldown/cjs_compat/cjs_default_member_call/) and the [React fixture](../../../crates/rolldown/tests/rolldown/cjs_compat/cjs_default_member_call_react/).
