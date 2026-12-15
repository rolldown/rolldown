# reference_needed_symbols

## Purpose

`reference_needed_symbols` translates each module's linking decisions into per-statement dependencies. For every import record, given the importer/importee pair plus the `WrapKind` chosen by `wrap_modules`, it records:

- the `SymbolRef`s the lowered code will reference (`init_foo`, `require_foo`, namespace objects),
- the runtime helpers each statement depends on (`__toESM`, `__reExport`, `__toCommonJS`, `__name`, `__require`),
- whether the lowering forces the statement to be side-effecting,
- a stable `import_<name>` rename for external/CJS namespace bindings.

It writes data; it does not decide what is included. `include_statements` is the next pass and consumes everything written here.

Source: `crates/rolldown/src/stages/link_stage/reference_needed_symbols.rs`.

Before this pass, cross-module optimization can re-analyze a statement that calls a pure function. For separate exports and direct parameter returns, it keeps potentially effectful reads even when the AST shows a simple identifier or a namespace member. A `NamespaceAlias` or unresolved namespace member can lower to a property read that invokes a CommonJS getter.

A synchronous `export function` whose parameters have no effectful defaults and whose only statement returns one of its plain parameters is pure once the linker has resolved its stable binding. The call is not pure when an argument reads a global variable, because that read can run a getter on `globalThis` or throw a `ReferenceError`. The linker can discard a statement using this proof when it only stores or discards plain values, including object data properties, object methods with static keys, array elements and calls covered by the same proof. Creating an object method leaves its parameters and body unevaluated. A statement with a computed key, a spread, or an operator or other call that consumes the result is analyzed without the proof, because these can run conversion code. The return value can carry a callback, so this proof cannot make a dynamic import in that callback unreachable.

## Pipeline placement

```
… wrap_modules → generate_lazy_export → determine_side_effects
  → bind_imports_and_exports → create_exports_for_ecma_modules
  → cross_module_optimization → refine_stmt_side_effects_with_imported_constants
  → recompute_analyzed_side_effects
  → reference_needed_symbols   ← this pass
  → prune_constant_branches → include_statements → patch_module_dependencies
```

This position matters for three reasons:

1. **`wrap_kind` and `wrapper_ref` must already exist.** Every CJS/ESM-wrap arm reads `metas[importee.idx].wrap_kind()` and dereferences `wrapper_ref.unwrap()`. `wrap_modules` and `generate_lazy_export` populate them.
2. **Module side effects must be final.** This pass copies the verdict `importee.side_effects` into the import-statement flags. `cross_module_optimization` and `refine_stmt_side_effects_with_imported_constants` relax statement flags after `determine_side_effects` runs. Thus `recompute_analyzed_side_effects` recalculates the module verdicts before this pass runs. Without this step, this pass keeps a side-effect-only `import './mod'` of a module that became side-effect free.
3. **`include_statements` must run after this pass.** It traverses `stmt_info.referenced_symbols` and joins `depended_runtime_helper` against included statements. Without the data from this pass, it silently drops wrappers and helpers from the output.

`prune_constant_branches` runs after this pass but skips statements containing import records,
so import-lowering dependencies stay intact. It removes only references witnessed exclusively
in dead subtrees and shares those branch decisions with finalization; see
[constant branches](../../constant-branches/implementation.md).

`determine_side_effects` propagates side effects from dependencies to their importers through a worklist. User-defined verdicts do not change. Re-exports that need wrapper initialization or a `__reExport` call also start propagation. Each module enters the worklist at most once, so each propagation takes O(modules + imports).

A recursive walk can cache a member of an import cycle as side-effect free too early. For `a → b → a` and `a → effect`, it can cache `b` as side-effect free before it reaches `effect`. A separate entry that imports `b` then loses the side effect. The fixture `crates/rolldown/tests/rolldown/tree_shaking/multi_entry_side_effect_cycle` tests this case.

## Dispatch

For each `(importer, stmt_info, rec)` triple this pass dispatches on `rec.kind`, the importee's `WrapKind`, and (for `Import`) whether the record is a re-export-all (`export *`).

### `Module::Normal` importees

- **`Import`, `WrapKind::None`, not reexport** — nothing recorded; flat ESM on both sides has no wrapper to call. Later stages still must check the canonical owner of live imported symbols: a non-wrapped barrel can forward a binding from a wrapped ESM module, and that owner still needs its `init_*()` call before the binding is read when the barrel does not execute in the same chunk — but only when the wrapper is reachable from the importer's chunk (declared there or registered as a cross-chunk import); otherwise the access flows through the barrel's namespace and the barrel's chunk performs the init itself.

  ```js
  // foo.js: export const x = 1;
  // index.js: import { x } from './foo';   → import { x } from './foo';   (unchanged here)
  ```

- **`Import`, `WrapKind::None`, reexport-all with `has_dynamic_exports`** — `side_effect=true`, set `ReExportDynamicExports`, push `__reExport`, importer & importee namespace refs. Covers the indirect-CJS case where a non-wrapped ESM intermediate forwards a wrapped CJS module's dynamic exports.

  ```js
  // bar.js (cjs): module.exports = { a: 1 };
  // foo.js: export * from './bar';          // wrap=cjs (forwarded)
  // index.js: export * from './foo';        // wrap=none, but bar's exports are dynamic
  //   → __reExport(index_exports, foo_exports);
  ```

- **`Import`, `WrapKind::Cjs`, not reexport** — push `wrapper_ref` (`require_foo`); push `__toESM` iff interop is needed; declare and rename the namespace ref to `import_<repr_name>`.

  ```js
  // foo.js (cjs): module.exports = { a: 1 };
  // index.js: import foo from './foo'; foo.a;
  //   → var import_foo = __toESM(require_foo()); import_foo.default.a;
  ```

- **`Import`, `WrapKind::Cjs`, reexport-all** — `side_effect=true`; push `wrapper_ref`; push `__toESM` and `__reExport`; when `treeshake.commonjs` is off, also push the importer namespace ref.

  ```js
  // foo.js (cjs): module.exports = { a: 1 };
  // index.js: export * from './foo';
  //   → __reExport(index_exports, __toESM(require_foo()));
  ```

  In CommonJS output, a user-defined entry whose `export *` chain reaches a bundled CommonJS module references its own namespace object (`entry_copies_namespace_to_exports`, set in `create_exports_for_ecma_modules`). This keeps the `__reExport` calls even with `treeshake.commonjs`, and the entry chunk copies the namespace onto `exports` (`render_chunk_exports`), as it does for an `export *` of an external module. The copy skips names that are ambiguous between ES module `export *` targets. It is left out, and the names stay missing, when the copy could be wrong or unused:
  - IIFE and UMD output, and `output.exports` set to `default` or `none` or resolving to `default`: there may be no `exports` object to fill.
  - `preserveModules`, or another user-defined entry on the chain: the chunk of that other module would export its namespace object as an extra export, and a cycle of entries can leave the namespace in another chunk.
  - The namespace object ends up in another chunk anyway: `render_chunk_exports` checks this and skips the copy.

  The copy also skips a name that two different modules provide when at least one of them is CommonJS (`ResolvedExport::ambiguous_across_commonjs`), as Node does. `add_exports_for_export_star` sets it: each name below a CommonJS module belongs to the first CommonJS module on its `export *` path, whose `module.exports` provides it at runtime. So the branches of one module's conditional `module.exports = require(...)` are not ambiguous, but two sibling CommonJS modules are. Names the linker cannot see statically are still copied first-wins.

- **`Import`, `WrapKind::Esm`, not reexport** — push `wrapper_ref` (`init_foo`); `side_effect = importee.side_effects.has_side_effects()`.

  ```js
  // foo.js (esm, wrapped): export const x = 1;
  // index.js: import { x } from './foo'; use(x);
  //   → init_foo(); use(x);
  ```

- **`Import`, `WrapKind::Esm`, reexport-all** — push `wrapper_ref` (`init_foo`); `side_effect=true` (a reexport-all of a wrapped ESM importee always runs, regardless of `importee.side_effects`). Additionally, when the importee has dynamic exports, push `__reExport`, set `ReExportDynamicExports`, and push importer & importee namespace refs.

  ```js
  // foo.js (esm, wrapped, has dynamic exports via re-export of cjs)
  // index.js: export * from './foo';
  //   → init_foo(); __reExport(index_exports, foo_exports);
  ```

  Exception: an importer in an `import defer` closure (`wrapped_by_import_defer`), in a build with one chunk, with an importee that has no dynamic exports. There, the eager rule applies: `side_effect = importee.side_effects.has_side_effects()`. Tree shaking then keeps the statement only for a used binding or a side effect, so an `export *` target that no code uses leaves the output, as in the eager build.
  - A target that stays in the output still gets its init call from the importer. The finalizer emits the excluded-statement targets (`transitive_init_targets`) in place of the excluded statement. Normally these targets are the wrapped modules that are included and in the chunk of the importer, so the call order is unchanged; when forwarding walks through a removed tracked `import defer` module, `collect_legacy_esm_init_targets` also emits surviving cross-chunk ESM wrappers so eager initialization still runs across chunks.
  - A tracked requester can also keep a barrel's wrapper to observe its completion after a deferred request. An excluded eager re-export still initializes that wrapper. A shared readiness lookup has a separate symbol and forwards eager initialization to the surviving wrappers.
  - One chunk means: code splitting is off, and at most one module has a user-defined or emitted entry point. Do not count `entries` here: before `include_statements`, it also holds each `import()` target.
  - Why one chunk only for `export *`: outside removed tracked barrels, the excluded-statement targets do not include a module in another chunk. With more chunks, a target in another chunk would lose its init call, and its init would run later than in native ESM.
  - A barrel that has a state record and dominates an untracked target stays in the output, because the wrapper of the target temporarily references the wrapper of the barrel across `include_statements` (`reference_tracked_dominators` / `unreference_tracked_dominators`). A deferred read must see that the barrel is evaluating while the target evaluates. See [the import defer design](../../import-defer/design.md#cycles).

- **`Require`, `WrapKind::None`** — nothing; a `require` against a flat-ESM importee that wasn't promoted is a no-op at this layer.

- **`Require`, `WrapKind::Cjs`** — push `wrapper_ref` (`require_foo`).

  ```js
  // foo.js (cjs): module.exports = 1;
  // index.js: const f = require('./foo');
  //   → const f = require_foo();
  ```

- **`Require`, `WrapKind::Esm`** — push `wrapper_ref` and the importee namespace ref. A used result requests `__requireESM` and records `UseCachedEsmRequire` when export names are fixed, the module has no explicit `module.exports` export, and the record is non-JSON. All other used results request `__toCommonJS`.

  ```js
  // foo.js (esm, wrapped): export const x = 1;
  // index.js: const f = require('./foo');
  //   → const f = (init_foo(), __requireESM(foo_exports));
  ```

- **`DynamicImport`, code-splitting on, CJS importee** — push `__toESM`; the chunk produced for the importee gets normalized at the call site.

  ```js
  // foo.js (cjs)
  // index.js: const f = await import('./foo');
  //   → const f = await import('./foo-chunk').then((m) => __toESM(m.default));
  ```

- **`DynamicImport`, code-splitting on, ESM/None importee** — nothing; the import becomes a chunk-level construct handled later.

- **`DynamicImport`, code-splitting off, CJS importee** — push `wrapper_ref` and `__toESM`.

  ```js
  // index.js: const f = await import('./foo');
  //   → const f = Promise.resolve().then(() => __toESM(require_foo()));
  ```

- **`DynamicImport`, code-splitting off, ESM importee** — push `wrapper_ref` and importee namespace ref.

  ```js
  // index.js: const f = await import('./foo');
  //   → const f = Promise.resolve().then(() => (init_foo(), foo_exports));
  ```

- **`AtImport` / `UrlImport`** — `unreachable!`. A JS module's import records cannot legally contain CSS-only kinds.

- **`NewUrl` / `HotAccept`** — no-op (asset reference / HMR metadata).

### `Module::External` importees

- **`Import`, reexport-all** — rename `rec.namespace_ref` to `import_<identifier_name>`. The `export *` itself is removed by a later pass; only the namespace name needs to be stable for de-conflicting. The record's chunk still imports the external; see `../../external-star-exports/implementation.md`.

  ```js
  // index.js: export * from 'lodash';
  //   → (removed; namespace ref renamed to `import_lodash`)
  ```

- **`Import`, named, output format ∈ `Cjs`/`Iife`/`Umd`** — `side_effect=true`; push `__toESM` iff `import_record_needs_interop` (default or namespace import).

  ```js
  // index.js: import lodash from 'lodash';                 // cjs output
  //   → const import_lodash = __toESM(require('lodash')); import_lodash.default;
  ```

- **`Require`, ESM-on-Node + `polyfill_require` option** — push `__require` symbol; defer `CallRuntimeRequire` meta on the import record so the finalizer rewrites the call.

  ```js
  // index.js: const fs = require('fs');                    // esm output, node platform
  //   → const fs = __require('fs');
  ```

- **`DynamicImport`, `Cjs` format + `!dynamic_import_in_cjs`** — push `__toESM`.

  ```js
  // index.js: const lodash = await import('lodash');       // cjs output, no dynamicImportInCjs
  //   → const lodash = await Promise.resolve().then(() => __toESM(require('lodash')));
  ```

- **Other external `rec.kind`** — no-op.

### Statement-level flags (checked independently of any specific record)

- `HasDummyRecord` → push `__require`. Set on `require(...)` calls without a resolvable target.
- `NonStaticDynamicImport` → push `__toESM`. For `import(foo)` / `import('a' + 'b')`.
- `keep_names && KeepNamesType` → push `__name`. The `keepNames` runtime implementation.

When `safely_merge_cjs_ns_map` has an entry for an importee, its `needs_interop` is authoritative for the `Import` / `WrapKind::Cjs` / non-reexport arm — overriding the per-record `import_record_needs_interop` check. The map records cross-importer agreement that several ESM importers can share one `__toESM` call.

## Invariants (the contract for `include_statements`)

After this pass:

1. **Wrapper and namespace `SymbolRef`s are in `referenced_symbols`.** If the lowered form mentions a wrapper call (`init_foo`, `require_foo`) or a namespace object (importer's or importee's `namespace_object_ref`), the corresponding `SymbolRef` is in `stmt_info.referenced_symbols`. Tree-shaking will drop anything not referenced; missing a push here = silently elided wrapper/namespace.
2. **Runtime helpers live in `depended_runtime_helper`, not `referenced_symbols`.** The lone exception is the external-runtime-`__require` polyfill arm, which pushes the resolved `__require` symbol onto `referenced_symbols` directly. `include_statements` joins this map against statement inclusion and pulls helpers in via `include_runtime_symbol`.
3. **`side_effect=true` is set whenever the lowered statement must run regardless of who reads it.** Includes `export * from 'cjs'`, `import 'esm-with-side-effects'`, all CJS-external imports under `Cjs/Iife/Umd`, and the dynamic-`__reExport` arms.
4. **Every CJS namespace import has a stable `import_<repr_name>` name.** Downstream rendering can rely on both `wrapper_ref` (set by `wrap_modules`) and the namespace name (set here) being settled.

A bug in any of (1)–(4) typically surfaces as a tree-shaking false-positive (helper or wrapper missing in output) or a de-conflict miss.

## Forwarding declarations in `include_statements`

Binding demand retains initialization as well as the declaration. In
`tree_shaking/include_statements.rs`, `demand_esm_initialization` retains a wrapped ESM owner's
wrapper and, through `retain_forwarding_declarations`, the import or re-export statements that
forward the binding to its consumer (`normal_symbol_exports_chain_map`); entry exports and bindings
read in included statements share this path. A forwarding statement whose importee is wrapped lowers
to that importee's `init_*()` call, so a wrapped barrel's wrapper initializes the module it
re-exports from, in source order and also when chunking places that module elsewhere.

A forwarding statement is retained only once its owner module is included; a declaration whose owner
is included later is retained at that point (`deferred_forwarding_refs`). In a module that never
joins the output the statement is dead, and its wrapper reference would otherwise include the
wrapped importee without any entry reaching it: debug builds assert in chunk assignment, release
builds emit a chunk no entry loads. The consumer then initializes the canonical owner itself, as the
`Import`, `WrapKind::None` arm under [Dispatch](#dispatch) describes.

## Implementation constraints

- **Parallel mutation through raw-pointer casts.** The pass walks modules in parallel via `par_iter()` (which yields `&NormalModule`) but writes to two of the importer's fields, `stmt_infos` and `depended_runtime_helper`. Both are mutated through `addr_of!(...).cast_mut()`. Safety relies on per-module isolation: each closure mutates only the importer it was handed, and all cross-module reads (e.g. `self.module_table[importee_idx]`, `self.metas[..]`) touch other modules' state through `&self`. Don't widen the casts beyond those two fields without rebuilding the safety argument.
- **Cross-record metadata writes are deferred.** The parallel walk borrows each importer as `&NormalModule`. It collects `CallRuntimeRequire` and `UseCachedEsmRequire` with their record IDs in the per-module `record_meta_pairs`. A serial pass applies the flags after the parallel walk joins.

## Notes for editors

- **`safely_merge_cjs_ns_map` overrides per-record interop.** When an entry exists for the importee, `info.needs_interop` is authoritative; a single per-record check would compute the wrong answer for the merged case.
- **`WrapKind::None` + `is_reexport_all` is intentional.** It exists for the "ESM importer re-exports a CJS-via-ESM intermediate that has dynamic exports" chain. Removing it breaks `__reExport` for indirect CJS reexports.
- **`commonjs_treeshake` gates the importer namespace-ref push in the `Cjs` reexport arm.** When on, `include_commonjs_export_symbol` handles that path; when off, the namespace ref is pushed unconditionally.
- **CSS import kinds are `unreachable!` here.** A JS module's `import_records` cannot legally contain `AtImport` / `UrlImport`; the panic is a guard against an upstream classification bug.

## Related

- [determine-module-exports-kind](../determine-module-exports-kind/implementation.md) — produces `wrap_kind` and `safely_merge_cjs_ns_map`.
- [module-execution-order](../module-execution-order/implementation.md) — orthogonal; `exec_order` is what `include_statements` uses to walk modules deterministically.
- `crates/rolldown/src/stages/link_stage/wrapping.rs` — populates `wrap_kind` and `wrapper_ref`.
- `crates/rolldown/src/stages/link_stage/tree_shaking/include_statements.rs` — the consumer of `referenced_symbols`, `side_effect`, and `depended_runtime_helper`.
