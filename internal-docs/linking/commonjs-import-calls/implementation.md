# Calls to named CommonJS imports

When `import { f } from './lib.cjs'` becomes a property read, `f()` normally becomes `(0, import_lib.f)()`. The comma keeps the call unbound. Calling `import_lib.f()` instead saves four minified bytes but passes the import object as `this`. The shorter form still reads the property at the call site, so it needs no extra binding or early property read. See [#12296](https://github.com/rolldown/rolldown/issues/12296).

The general CommonJS rule requires two checks before the finalizer can drop the comma.

1. **The assigned function cannot observe the receiver.** The scanner recognizes unconditional `exports.f = function …`, arrow functions and references to local functions. It checks local bindings after the scan so a hoisted declaration can follow the assignment. It reuses the [`NeverReadsThis` analysis](../../code-splitting/implementation.md) for locals. Direct `eval`, top-level `this`, a reference to `module`, a prototype change or any reference to `exports` outside the recorded static writes prevents the optimization. The module view retains only names assigned once.
2. **No other module can replace that property.** In `update_cjs_module_meta`, entry points, default and namespace imports, star exports, dynamic imports and ordinary `require()` calls expose the object. A file consisting solely of `module.exports = require('./impl')` forwards the same object. Exposure follows these links to the defining module, including when one path imports the implementation directly. This is why the linker checks the owner of the resolved export. Conditional or modified re-exports use the ordinary `require()` rule. Preserved modules and HMR keep the guard.

In a non-strict CommonJS wrapper, an Annex B block function can overwrite a same-named top-level `var` or function. The block has its own symbol, so the outer binding has no write reference for that assignment. The scanner invalidates `NeverReadsThis` for these bindings after visiting all declarations, even when the source has a `'use strict'` directive that the wrapper may omit.

On an export symbol, `CjsFunctionNeverReadsThis` records the scanner's proof that the assigned function never reads its receiver. On a named import, the same flag permits a member call. The linker marks the import after both general checks or when the React rule below applies. The finalizer reads the flag before following the namespace alias. Ordinary calls, optional calls and tagged templates use the same rule. [Inline common chunk bridges](../../inline-common-chunks/implementation.md) retain their own guard.

## Tree shaking methods on the exports object

In `exports.get = get`, calling `service.get()` can read a sibling export through `this` even when the importer never names that sibling. The scanner adds a reference to the CommonJS namespace to the **assignment** if the function may access sibling exports or the value is unknown. Tree shaking follows that reference only when the assignment survives. Attaching it to the declaration would keep unrelated exports when prototype writes keep a function alive but its export is unused.

The scanner attributes each `this` to the nearest ordinary function. Arrows inherit the surrounding receiver. A method on an object returned by a factory has its own receiver, so its `this` does not keep the factory's sibling exports alive. The scanner checks the assigned function even when several assignments share an `if` block or comma expression.

An inline function or stable local function that only writes fields like `this.props = props` can still be tree-shaken by export. The scanner checks the field names against **all** exports after scanning the module, since `exports.props` might appear later. This keeps React's `Component` and `PureComponent` constructors small. They still need their original receiver when called.

When a write matches an export, `new Server(1)` writes `this.port` on the instance, while `ns.Server(1)` can write it on the namespace. If the module only writes to static export names locally, the scanner marks the assignment with `CjsWritesExportViaThis`. Tree shaking keeps the namespace for that assignment unless the linker proves that consumers only use named imports. A matching write still prevents [constant inlining](../../inline-const/design.md). Reads, dynamic keys and escaping `this` keep the namespace regardless of the importer.

An undecorated class requires `new`, so its constructor cannot receive the exports object. This applies to a class expression exported directly and to a class declaration or expression exported through a stable local binding. At class definition time, `extends this.Base` and computed keys like `[this.key]()` can still read the wrapper's `this`, so the scanner references the namespace there.

A conditional assignment of an inline function that never uses `this` also permits tree shaking, but the condition prevents the named-call optimization.

A known non-callable value such as a `Symbol.for(...)` result needs no receiver. An arrow that captures the CommonJS wrapper's `this` references the namespace where the capture occurs. See [#12429](https://github.com/rolldown/rolldown/issues/12429) and the [fixture](../../../crates/rolldown/tests/rolldown/tree_shaking/commonjs/).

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

Rolldown reads a statically known export of a CommonJS default import from its interop copy, so `lib.foo` becomes `import_lib.foo`. A call such as `lib.foo()` or `ns.default.foo()` keeps `.default` instead, so `foo` gets the default value as its receiver, as in esbuild's output. This adds eight bytes to each such call. The audited React exports above skip `.default` in the same modes, so `React.useState()` stays `import_react.useState()`. An export inlined as a constant replaces the whole access (`lib.foo?.()` becomes `null?.()`), because a constant is never a function. See [#12436](https://github.com/rolldown/rolldown/issues/12436), the [fixture](../../../crates/rolldown/tests/rolldown/cjs_compat/cjs_default_member_call/) and the [React fixture](../../../crates/rolldown/tests/rolldown/cjs_compat/cjs_default_member_call_react/).
