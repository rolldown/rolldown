# Import defer — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

With `experimental.importDefer`, a build keeps the deferred evaluation of `import defer * as ns from './x.js'` when the build has a shape that the deferral supports (see "Whole-build fallback"). Each module of a deferred closure gets a lazy wrapper: `init_x` for an ES module, `require_x` for a CommonJS module. An ES module of a closure that reaches a top-level `await` also gets a state record (see "Top-level await"). The first access to the deferred namespace calls the wrapper of the target, and that wrapper calls the wrappers of the modules that the target imports. Any other build lowers each deferred import to a normal import, with a warning. An async-order fallback can emit additional ESM chunks.

A build with more than one chunk also keeps the deferral. The chunk that holds a deferred module does not run the module when it loads. A chunk with an eager importer of the module initializes it after its import of that chunk (see "Lazy hosts"). When a common chunk cannot keep that order, it runs the module at load, as the build without `import defer` does (see "Run at load").

`import.defer('./x.js')` also keeps the deferral: its promise gives the deferred namespace object of `x.js`, and the call evaluates nothing (see "`import.defer()`"). Dev mode turns the option off (`crates/rolldown/src/utils/prepare_build_context.rs`).

All output formats keep the deferral of the modules in the bundle. For an external module, `cjs` output loads the module at the first access, and `esm` output keeps `import defer` and `import.defer()`. A build falls back when its output format evaluates an external module of a closure before the first access (see "External modules").

In `esm` output, the private modules of a deferred module run in its wrapper, with no wrapper of their own (see "Deferred groups").

Example (fixture `topics/import_defer/basic`, output shortened):

```js
// main.js
import defer * as dep from './dep.js';
import { log } from './log.js';

export const before = [...log];
export const value = dep.value;
```

```js
function init_dep() {
  return (init_dep = __esmMin(() => {
    init_log();
    log.push('dep');
  }))();
}
// main.js
init_log();
const before = [...log];
const value = (init_dep(), 1);
```

## Scan

- The scanner sets `ImportRecordMeta::DeferPhase` on the record of each `import defer` (`scan_import_decl` in `crates/rolldown/src/ast_scanner/mod.rs`), and on the `DynamicImport` record of each `import.defer()` (`crates/rolldown/src/ast_scanner/impl_visit.rs`). With the option off, the pre-processor removes the phase before the scan, so no record has the flag.
- The scan results are the results of an eager import, as with the option off. A deferred namespace is in `namespace_object_symbol_ids`, so a read `ns.foo;` has no side effect, and a write `ns.foo = 1` gives the `assign_to_import` error.
- The scanner also saves the results of the deferred import in `EcmaView::import_defer_scan`:
  - `eval_flags`: the flags of each statement that change when a read of a deferred namespace has a side effect (the read evaluates the module). A second `StmtEvalAnalyzer` run (`with_deferred_namespaces`) gives them. Both runs read the same `constant_export_map` of the scan.
  - `namespace_writes`: the data of the `assign_to_import` error of each write to a deferred namespace. The scanner does not report these errors. A deferred namespace rejects a write at run time, so a build that keeps the deferral has no error.

## Whole-build fallback

`apply_import_defer_support` (`crates/rolldown/src/utils/import_defer_fallback.rs`) decides one time for each build. `scan_modules_impl` (`crates/rolldown/src/bundle/bundle.rs`) calls it after `normalize_scan_stage_output_and_update_cache`. Thus it sees all modules, also in an incremental build that scans only some of them. The cache keeps its own copy of the scan output, so the changes do not go into the cache.

The build keeps the deferral when all of these conditions are true:

1. A group with `includeDependenciesRecursively: false` cannot introduce a cycle through an ungrouped dependency. `can_isolate_group_dependencies` checks all possible regex matches. No matches and leaves need no special placement. For a group containing a synchronous deferred ESM subtree, every path leaving the group must stay outside all groups. Direct edges within a single fixed group are safe when filters and splitting cannot separate those modules. After the actual assignment, `deferred_group_dependencies` follows load edges and `isolate_deferred_group_dependencies` separates these descendants from potential importers before placing the runtime. See [manual code splitting](../manual-code-splitting/implementation.md).
2. The output format does not evaluate an external module of a deferred closure (a target and its dependencies) before the first access (`deferred_closures`). A deferred import of an external module counts too. The rules for each format are in "External modules".
3. A later eager request after async preparation must already run in an initializer or be safe to wrap. `can_wrap_eager_sibling` checks the full static graph. It accepts a bundled JavaScript or TypeScript module with synchronous dependencies, even when the root has its own top-level `await`. An eager sibling can prepare a deferred request or have private async dependencies at any position. The scheduler starts their siblings before waiting, so a final synchronous import can release both the deferred preparation and a private dependency. A return to the eager sibling is private when its only static requests come from the original importer and the returning module. The scheduler treats the return as a back edge in the current evaluation. A third importer, other shared async dependencies, an eager edge back to the async closure and external dependencies can still require separate loader evaluation. A direct external in a single chunk already runs before the body with the option off.

4. With `preserveModules`, an eager cycle can call an exported function or read a re-exported deferred namespace before the importer runs. The scan also checks synthetic defaults, which can be anonymous function declarations. In normal ESM output, `preserved_importer_cycle` checks the importer's bundled targets together. If the importer is outside the deferred closures and its hosts contain only synchronous, acyclic ESM wrappers and CommonJS leaves without dependencies, `preload_deferred_cycle_hosts` orders those files before all potential readers. This moves declarations, including the runtime helpers, while leaving the calls that evaluate user code at the original access points. Keep the fallback for hosts that could start evaluation or return to the cycle during loading, and for formats and wrappers where the reader can load through a separate facade or the binding lives in the importer. Cycles reached only through deferred edges do not trigger this check.

5. Consecutive deferred ESM requests share a single gather across chunk boundaries. A mixed list, including an eager request before a deferred one, can need concurrent startup. An entry, dynamic import, `require()`, or the preparation of a module with its own top-level `await` can enter a wrapper through eager imports. `EarlierRequests` records the bodies earlier requests start. Deferred preparation starts modules with their own `await` and evaluates their eager dependencies. Synchronous modules reached only through preparation stay lazy. A later request that starts no new body needs no scheduling. A new body can also wait safely if it already depends on every earlier top-level `await` through acyclic static imports. An evaluating ancestor in a cycle can bypass the wait. Where independence is possible, mark the importer for `__esmStart` if all the necessary initializers can run in its body. Otherwise keep the fallback.

For an async-order fallback with ESM code splitting, the scan records the importers whose static deferred requests it lowered and the parent that requires native startup of a later sibling. After grouping, `split_async_fallback_chunks` follows their static dependencies. At a module with an async dependency, the loader must be able to start each sibling, including a synchronous one that releases the wait. Count a private linear chain within one chunk as a single evaluation boundary. A chunk containing an async boundary and a second boundary normally splits so the ESM loader can schedule them independently.

A self-contained entry can keep its consumers together when it has one module with its own top-level await and its modules form layers of consumers. The async module occupies a layer by itself. Each consumer must depend on every member of the preceding layer. No consumer can then release the pending await, and any failed layer rejects the entry. The async module gets its own native chunk. If it has synchronous prerequisites, they share a separate chunk so a throw there stops the import walk before a later sibling starts. The entry stays synchronous, so its own importers run in the same job as the consumers, before microtasks those consumers queue. Ready siblings run in source evaluation order in the same job, even if one throws. The first thrown value propagates before the next layer. A sibling whose bindings must stay visible outside its body keeps native module boundaries.

The pass runs before runtime placement and keeps each entry’s filename. With `strictExecutionOrder`, wrappers await their imports even across chunk boundaries, so the eager fallback keeps its usual layout.

When the build keeps the deferral, the saved `eval_flags` go into `stmt_infos`. The new flags are the union of both runs, because the deferred run only adds side effects. A module with `DeterminedSideEffects::Analyzed(false)` gets `Analyzed(true)` when one of its statements gets `UnknownSideEffect`.

When the build falls back, `DeferPhase` goes away from each record. If the build has a write to a deferred namespace, the saved errors fail the build with the hooks of a scan error (`buildEnd` and `closeBundle` get the errors). Else each deferred import gets an `UNSUPPORTED_FEATURE` warning that names the reason. The warning of an `import.defer()` call says that the call becomes `import()` (`UnsupportedReason::messages`). The linker uses the eager scan results. An async-order fallback can emit the additional ESM chunks described above.

## Link stage

- `sort_modules` places modules in source request order. Moving a deferred edge after an eager sibling can place the sibling first in their shared chunk, even when another entry imports the deferred target eagerly before that sibling. Chunk import ranks visit bundled deferred requests last. Loading a shared chunk to obtain a deferred binding can run unrelated eager code in it. Native deferred external imports keep their source position because they can start a top-level `await`.
- `wrap_import_defer_closures` (`crates/rolldown/src/stages/link_stage/wrapping.rs`) gives `WrapKind::Esm` to each ES module of each closure, `WrapKind::Cjs` to each CommonJS module, and sets `wrapped_by_import_defer`. The loop of `wrap_modules` then wraps the rest of their graph, as for any wrapped module. A closure module that a `require()` loads uses the same wrapper, so the module evaluates one time, at the first call or access.
- `create_deferred_namespaces` adds a facade statement that declares `x_deferred` for each ES module target. `advance_import_tracker` (`bind_imports_and_exports.rs`) binds each deferred star import to `x_deferred`. Thus all deferred imports of a module read one object, also through `export { ns }`. A CommonJS target gets its symbols from `create_deferred_cjs_namespaces` (see "CommonJS targets").
- A JSON module has no wrapper: `generate_lazy_export` removes it (`unwrap_json_module`), and `json_object_expr_to_esm` makes new symbols and statements for the module. Thus `create_deferred_namespaces` runs after `generate_lazy_export`. A deferred access to a JSON module calls nothing, because the module has no visible evaluation.
- `resolve_member_expr_refs` records each access to `x_deferred` (`ns.foo`, `'foo' in ns`) in `deferred_access_targets`. The access resolves as for an eager namespace, so `ns.foo` reads the binding `foo` or its inlined value. Two exceptions:
  - A write (`ns.foo = v`, `ns.a.b++`, `delete ns.foo`) keeps `x_deferred`, whose traps reject the write. In non-ESM output when `output.strict` is not `StrictMode::Always`, `resolve_member_expr_refs` also records direct single-hop static and dynamic computed-key writes and deletes (including through an eager namespace forwarding a deferred namespace) in `deferred_namespace_writes`; exported object mutations, aliased writes, and `iife`/`umd` deferred externals (which have no proxy) are not recorded.
  - The key `then` is always absent, and a read of it evaluates nothing: `ns.then` gives `undefined`, and `'then' in ns` gives `false`.
- `reference_needed_symbols` adds the wrapper of the target to each statement with a deferred access.
- In a build with one chunk, the `export *` statement of a closure module follows the eager rule. Tree shaking keeps it only for a used binding or a side effect, so an `export *` target that no code uses leaves the output (fixture `treeshake_export_star`). With more chunks, the statement always stays. See `../linking/reference-needed-symbols/implementation.md`.
- A static member read through a re-exported deferred namespace initializes the target at the expression, including when an eager barrel forwards the binding. A separate eager import of the target keeps its own init obligation. A deferred record is not an init obligation (`crates/rolldown/src/esm_init_obligations.rs`), and the init walks of the generate stage do not follow it (`compute_wrapped_esm_init_metadata.rs`). The link-time passes do not treat a read of a deferred namespace as pure (`refine_stmt_side_effects.rs`, `cross_module_optimization.rs`).

## Generate stage

- The finalizer removes the statement of a deferred import, because the import evaluates nothing.
- A deferred access evaluates the target before reading the value (`wrap_deferred_access` in `crates/rolldown/src/module_finalizers/impl_visit_mut.rs`): when source member accesses survive rewriting (including optional chains and folded constants such as `(void 0)?.method`), the evaluation attaches below those surviving accesses (`(init_x(), obj).method`, `(init_x(), require_x.obj).method`), preserving `this` on member calls (`ns.obj.method()`) and optional short-circuiting (`ns.obj?.method()`). When namespace resolution consumed the whole source chain, the whole binding read stays inside the sequence (`(init_x(), require_x.read)()`, `(init_x(), import_source.read)()`) so a generated chunk or CommonJS exports object does not become the call receiver. A target with no wrapper (a JSON module) keeps the plain access.
- Writes/deletes in `deferred_namespace_writes` get a local `TypeError` fallback in sloppy non-ESM output (`wrap_deferred_write`, `deferred_write_setter_target`, and `deferred_write_throwing_proxy` in `crates/rolldown/src/module_finalizers/impl_visit_mut.rs`): assignments/updates lower to `(expr, (() => { throw new TypeError(...); })())`, logical assignments wrap their RHS when the finalized target is static (`x_deferred.foo`) and wrap the base namespace in `new Proxy(ns, { __proto__: null, set: () => { throw new TypeError(...); } })` when the finalized target stays computed so both `GetValue` and write-time `PutValue` key coercions run in spec order without inheriting `Object.prototype` traps, deletions lower to `delete ... || (() => { throw new TypeError(...); })()`, static destructuring/`for-in`/`for-of` targets lower to `{ set _(_) { throw new TypeError(...); } }._`, and computed destructuring/`for-in`/`for-of` targets replace their base object with `new Proxy({}, { __proto__: null, set: () => { throw new TypeError(...); } })` so `ToPropertyKey` runs at `PutValue` rather than reference evaluation. `fixed_names_in_module_body` (`crates/rolldown/src/utils/renamer.rs`) reserves `TypeError` and `Proxy` when `deferred_namespace_writes` is non-empty (fixture `namespace_write`).
- The init wrapper of a closure module is the hoisted form `function init_x()` (`esm_wrapper_decl_kind`).
- The closure of that wrapper has the PIFE hint also for `platform: 'neutral'`, unless `optimization.pifeForModuleWrappers` is `false` (`is_pife_for_deferred_module_wrappers_enabled`, fixture `pife_neutral`). See [design.md](./design.md#pife-hint-of-deferred-wrappers).
- When tree shaking keeps the facade statement, `x_deferred` gets its declaration after the namespace object of the target: `var x_deferred = __deferNs(() => (init_x(), x_exports), x_exports)`. A kept `x_deferred` also keeps the namespace object (`module_namespace_is_referenced` in `code_splitting.rs`). A module with dynamic exports (`export *` from CommonJS) gets no second argument: the keys come from the first evaluation.
- `__deferNs` (`crates/rolldown/src/runtime/runtime-defer.js`) returns a `Proxy` that evaluates the module for each operation with a string key other than `then`. The runtime module has it only with the option on (see `../runtime-helpers/implementation.md`).

## CommonJS targets

With `preserveModules` in ESM output, `generate_chunks` puts a CommonJS module of a deferred closure in a common chunk behind its original file. The file still has `export default require_x()`. Deferred consumers, `require()` calls and wrapped parents use the factory in the common chunk. An eager importer can load the facade as an init chunk (`add_lazy_host_init_chunks`), including as the last sibling after a pending top-level `await`. An eager default binding needed by a cycle (`preserved_cjs_default_ref`) belongs to the facade, so a hoisted function can read it before the importer body runs. See [module execution order](../linking/module-execution-order/implementation.md).

In CommonJS output, a user entry can assign the result of `require_x()` to `module.exports` at load. A consumer that needs the factory gets it from a separate implementation (`generate_chunks` for preserved modules, `chunk_exports_internal_symbols` for a bundled entry). The `default` getter of a preserved CommonJS file normally returns the exports. A direct deferred target therefore gets a separate implementation unless a lazy dynamic host already exposes its factory.

`import defer * as ns from './x.cjs'` uses two bindings (`create_deferred_cjs_namespaces` in `crates/rolldown/src/stages/link_stage/wrapping.rs`):

- `import_x` holds the reader from `__cjsNamespace`. A static access calls it, also when an export was inlined. A nested call such as `ns.obj.method()` keeps `obj` as its receiver. An `in` check uses the returned namespace as its right operand.
- `x_deferred` is the deferred object from `__deferCJS`. An escape (`f(ns)`, `export { ns }`), a write or a direct method call or tag needs it. The scanner marks `ns.fn()` and `ns.fn?.()` with `MemberExprRef::is_deferred_receiver`. The linker keeps the proxy for these calls because a method can return `this`, exposing the namespace even without another escape in the same file. Its keys come from the first completed evaluation. `push_deferred_cjs_proxies` declares each live object next to `require_x` in the target. A hoisted function and a re-export in an eager cycle can then expose the object before the importer runs. A preserved ESM cycle loads a CommonJS leaf's declarations before its readers, just as for ESM hosts. `update_cjs_module_meta` records the proxy as a namespace of its target, so tree shaking retains the keys when the object escapes.

The import statement declares `import_x` and references `require_x` (`crates/rolldown/src/stages/link_stage/reference_needed_symbols.rs`). Two rules differ from an eager import:

- The statement keeps the side-effect flag of the target, though it runs nothing. Tree shaking includes a deferred target with side effects as a dependency of its importer, because `meta.dependencies` has the deferred records. When nothing reads the namespace, this statement is the only reference to `require_x`. Without the flag, the module stays but its wrapper goes: the finalizer writes the body at the top level, so the module runs at startup, and two such modules can declare one top-level name twice (a `SyntaxError` in `esm` output).
- A static access or an escape references `__cjsNamespace`, which keeps `__toESM`. An unused namespace adds neither helper. Each deferred namespace needs interop, even if the eager importers of the same module use only named bindings.

Importers share one reader per factory and interop mode. The factory owns the record. Two separate builds can assign the same execution order to different modules and load one identical runtime file, so a numeric ID in a runtime-wide table could return the wrong module's exports. The CommonJS wrapper (`__commonJSShared`) marks the target ready on successful return, regardless of whether a deferred read or an ordinary `require()` started it. Even a single deferred binding can be read recursively. A callback during the factory can read the current exports. The reader caches its interop namespace and the proxy seals its keys only after completion. If the factory throws, its wrapper caches the exact thrown value and rethrows it on every later load, so no reader can publish partial exports. Other CommonJS modules keep their usual wrappers.

An unread deferred import still keeps `require_x` and `var import_x;`, and nothing calls them. The wrapper is `/* @__PURE__ */`, so a minifier can drop both. An unread `import defer` of an ES module with side effects keeps `init_y` in the same way.

### Shared CommonJS namespaces

`deferred_cjs_target` holds the two optional proxy declarations, one per interop mode. A static import that escapes binds to the appropriate symbol in the target. A dynamic request passes the factory to `__cjsNamespace` and gets the same object via `__deferCJS`. An external in CommonJS output uses a local declaration because it has no bundled factory. A direct method call or tag can run before that declaration in an eager cycle. `DeferredAccess::ExternalCall` gets the same proxy via `__deferNsCached` at the call site.

`merge_deferred_cjs_namespaces` (`crates/rolldown/src/stages/generate_stage/code_splitting.rs`) shares the local reader variable after `merge_cjs_namespace`. It groups unwrapped importers by chunk, CommonJS module and interop mode. Strict order wrappers are assigned later, so this merge is disabled with `strictExecutionOrder`.

Each group keeps one `import_x` declaration in its first live importer by execution order. A symbol exported to another chunk stays the canonical symbol for that group, even if another importer owns the first declaration. The finalizer skips the remaining declarations listed in `ChunkGraph::merged_deferred_cjs_namespace_refs`. Each reader assignment uses its importer's interop mode.

Tests: `commonjs_shared_namespace` (two files, two imports in one file, a `.mjs` importer, a wrapped importer, two objects that the entry exports, a `strictExecutionOrder` variant with no merge, and a `cjs` variant), `commonjs_eager_import_no_interop` (an eager import with no interop and a deferred import of each module, with no other user of `__toESM`, and a `cjs` variant), `commonjs_unread_namespace_keeps_wrapper` (unread deferred imports of two CommonJS modules that both declare `snapshot`: the entry parses, runs neither module and has no `__toESM`), `commonjs_escape`, `commonjs_target`, `commonjs_traps_before_evaluation`, `commonjs_write_and_call` and `named_commonjs_reexport`. `json_target` checks a JSON target.

## Top-level await

A deferred import of a module that has a top-level `await`, or that reaches one through static imports, has a preparation (spec `GatherAsynchronousTransitiveDependencies`): the importer waits for the modules with top-level `await` first. A later access then evaluates the rest of the closure synchronously. The access throws a `TypeError`, and evaluates nothing, when a module that it needs is still evaluating (spec `ReadyForSyncExecution`).

- Syntactic top-level `await`. The async status of a source module includes unreachable code. `PreProcessEcmaAst` checks for a module-level `await`, `for await` or `await using` before dead code elimination in ESM builds with the option enabled. It skips function bodies. If no such operation survives the scan, `ImportDeferScan::erased_tla` keeps the original span. The fallback checks consider that flag. Only a build that keeps deferral promotes it to `EcmaModuleAstUsage::TopLevelAwait` for the closure and its scheduled eager siblings. This keeps the cached scan, unrelated modules and ordinary fallback builds unchanged. A live wrapper with the flag stays async even if no `await` statement remains. For example, `throw undefined; await 0` rejects preparation and lets later requests start.
- The early flag. `wrap_modules` and `reference_needed_symbols` run before tree shaking, and `compute_tla` runs after it. Thus `mark_tla_before_tree_shaking` (`crates/rolldown/src/stages/link_stage/compute_tla.rs`) sets `is_tla_or_contains_tla_dependency` before tree shaking: for each module with `await` at the top level, and for each module that reaches one through `import` records. `compute_tla` then sets the final flag, which is a subset.
- Tracked modules. `track_import_defer_modules` (`crates/rolldown/src/stages/link_stage/wrapping.rs`) takes the graph of the requested modules (`import` and `import defer` records) between the ES modules of the closures. It tracks deferred targets, entries, async modules, the targets of `require()`, `import()` and importers outside the graph, and the modules of `independently_entered_modules`, along with their static importers in the closure. The reasons are in [design.md](./design.md#cycles).
  - `independently_entered_modules` adds a virtual root with an edge to each starter and computes the dominator tree (`petgraph::algo::dominators::simple_fast`). The starters are the targets, the entries that are not only dynamic, and the modules that a `require()` or an importer outside the graph starts. A module that a target reaches gets a record when its immediate dominator is the virtual root.
  - An `import()` call in the graph is a starter only when a target that shares a module with the reach of the call does not dominate the importer, or reaches a top-level `await`. Each target is a starter, so the virtual root is its immediate dominator, and at most one target dominates a module. Thus a call whose reach shares modules with two targets is a starter. Two passes over the graph give up to two of the targets that share a module with the reach of each module (`TargetSet`). A new starter can change the dominators of the other calls. It changes only the modules that the target of its call dominates, so one dominator tree is enough: a walk from each new starter visits the modules that this target no longer dominates, and a call of such a module is a starter too. A second dominator tree then includes the new starters. Each step takes linear time, plus the two dominator trees. The reasons are in [design.md](./design.md#cycles).
  - With `preserveModules`, each file can have an outside importer. `import_defer_tracked_deps` lists the tracked static requests in source order. With the default profiler settings, an isolated synchronous target uses `__esmSync` instead. Its eager calls reuse an in-progress evaluation, and a deferred read during that evaluation throws. After a successful evaluation, a call checks only its `done` flag.
  - Tests: `shared_dep_reentry`, `shared_dep_transitive_reentry`, `dynamic_start_shared_reentry`, `dynamic_start_dominated`, `dynamic_start_after_failed_target` and `dynamic_start_after_failed_preparation`. Only the last one fails when no `import()` call is a starter: the target of a call always has a record, and in the other shapes the walk finds that record. In `dynamic_start_after_dynamic_start`, a call is a starter only after another call: its snapshot changes when the walk does not make the second call a starter. The unit test `independently_entered_modules_matches_rounds_of_calls` compares the function on random graphs against rounds of calls, with a new dominator tree in each round.
  - Before tree shaking, `reference_deferred_completions` finds side-effect-free tracked modules with a tracked static deferred request. It follows their eager importers through other side-effect-free tracked modules. A live requester keeps the wrapper of each such dependency. Eager re-exports then initialize it at its original position, where its completion becomes observable (fixture `completed_deferred_barrel`).
  - After tree shaking, `contract_tracked_dependencies` follows removed records in request order and lists the surviving dependencies. It adds their readiness symbols to the wrapper statement and `used_symbol_refs_builder` for cross-chunk linking, and also marks surviving ESM wrappers transitively reachable through eager imports of removed tracked modules so `collect_legacy_esm_init_targets` can forward cross-chunk eager initialization through removed tracked barrels. Fixtures `removed_reexport_reentry` and `removed_cycle_member_reentry` exercise this forwarding.
  - `shared_deferred_lists` counts distinct surviving requesters and dependencies on either side of a removed record. Both walks stop at surviving wrappers and cap the count once it is large enough to justify a shared lookup. A selected barrel gets a separate hoisted lookup (`deps_*`) with an empty synchronous body. Only readiness walks reference its symbol. Eager re-exports still forward through the removed wrapper (fixture `shared_barrel_readiness_list`).
  - `shared_deferred_eager_inits` runs the same bounded endpoint check for excluded eager re-exports of live ESM-wrapped requesters reaching surviving ESM wrappers through a removed tracked barrel. A selected barrel gets a separate hoisted `__esmState` initializer (`eager_*`, `SharedDeferredEagerInit`) that calls each surviving target (or nested `eager_*`) in source order, passing itself as the tracked caller (and awaiting TLA targets via `__esmDepDone`). Branching removed barrels in the same strongly connected component of the removed eager-import graph are kept or dropped as an atomic unit so a surviving helper never inlines a dropped cycle member's back edge ahead of its own leaves (`prune_shared_eager_inits`). When a selected barrel is TLA-tainted, `contract_tracked_dependencies` ensures it also hosts a `deps_*` lookup and prepends `eager_*` to `deps_*`'s dependency list so `__esmPrepare` and `__esmDefer` observe `eager_*` while it is still settling in state `4` (`evaluating-async`) after its TLA leaves complete, while `deps_*` itself stays unevaluated. `collect_legacy_esm_init_targets` normalizes `Direct` to `ViaRemovedTracked` before recording a visit to a removed tracked module (skipping cyclic back edges when a cycle is inlined), stops at `eager_*`, and emits `WrappedEsmInitTarget::SharedDeferredEagerInit`, while `deferred_groups` keeps its leaf targets unmerged. Because `eager_*` is distinct from both `deps_*` and `wrapper_ref`, readiness checks still traverse `deps_*` to the leaves and selective eager imports through the barrel do not over-evaluate unused leaves (fixture `shared_barrel_eager_init` and `packages/rolldown/tests/behaviors/import-defer-evaluation.test.ts`).
  - `track_import_defer_modules` also returns each module with no record and its nearest strict dominator with a record (`preserveModules` tracks every closure module, so this list is empty there). `nearest_dominator` keeps the result of each walk up the dominator tree, so the walks of a long chain of modules take linear time. Right before `include_statements`, `reference_tracked_dominators` adds the wrapper of that dominator to the references of the wrapper statement of the module, and `unreference_tracked_dominators` pops those synthetic edges right after `include_statements` (before `patch_module_dependencies`) so they do not pollute module dependencies or cross-chunk links. Thus an included module with no record always has an included dominator with a record. Tests: `removed_star_barrel_reentry`, `removed_star_barrel_chain_reentry` and `removed_namespace_barrel_reentry` fail without the reference. The chain fixture also fails when the reference skips a dominator that has no record.
- State records. The init wrapper of a tracked module is `__esmState(body, deps, flags)`, not `__esmMin` (`EsmWrapperStmtOptions::state` in `crates/rolldown_ecmascript_utils/src/ast_factory.rs`). The record has the state of spec `InnerModuleEvaluation` (evaluating, evaluating-async, evaluated, error), the stack indexes and the error. `deps` returns the init functions of the tracked requested modules that stay in the output (`contract_tracked_dependencies`). With `profilerNames`, the property initializer gives the body its module name before the wrapper receives the callable. An async body calls `__esmEnd(init_x)` at its end and `__esmFail(init_x, e)` for an error. The comments in `crates/rolldown/src/runtime/runtime-defer.js` describe each field and helper.
- The import forms in the body of a tracked module `bar` (`import_stmt_init_expr` in `crates/rolldown/src/module_finalizers/mod.rs`):
  - `init_foo(init_bar)` when `foo` is also tracked. The record of `foo` gets the importer, so the walk follows the evaluation order.
  - `__esmDepDone(init_foo(init_bar), init_foo, init_bar) || await init_foo(init_bar)` when `foo` also has the early flag. The body waits only when `foo` did not finish, so the body of `bar` runs synchronously after a preparation.
- The preparation. Consecutive deferred ESM requests share a gather whose roots are their distinct tracked init functions in source order. An eager import or a transferred initialization ends the sequence. The statement of a deferred import of a module with the early flag becomes `__esmGather(init_foo, init_bar) || await __esmGather();` (`deferred_import_preparation_stmt`). `init_bar` is absent when the importer is not tracked. The first call walks the records from `foo` and starts the gathered roots in request order. It returns `true` for an empty gather. Otherwise the second call retrieves the promise for the pending evaluations. A synchronous error from a static dependency stops the walk before the next sibling starts. A throw from the module’s own top-level-await body rejects its evaluation asynchronously, even before its first suspension. The wrapper catches static initialization and the user body separately to preserve that distinction. Each started sibling gets a rejection handler. Awaiting a thenable supplies the resolving functions for the group even if user code has replaced the global `Promise`. A rejection from any gathered module rejects the preparation. `reference_needed_symbols` keeps the statement also when `foo` has no side effects.
- Mixed requests. A later eager request can itself be a deferred target in another entry (#12365). Waiting for a gather before its `init_*` can deadlock. For a marked importer, `wrap_import_defer_closures` wraps any additional eager requests starting with the first one that can suspend. The additional wrappers retain lexical `arguments` and direct `eval`. An independent async root needs a state record for startup errors. No deferred read reaches these new wrappers.
- `start_async_siblings` takes the generated static initialization statements, including calls restored for removed re-exports. It leaves imported bindings in module scope. Each callback for `__esmStart` returns an array of deferred roots, a generated eager wait, or a synchronous completion signal. In particular, it discards the value of a CommonJS assignment even if the object has a `then` method. `__esmCollect` discovers the roots at the position of the request, after earlier callbacks may have replaced hoisted bindings. `__esmRunRequests` observes each promise directly. Adding a promise around a group of deferred roots can make a later rejection win. A tracked eager initializer uses `__esmDepDone` even without a tracked caller to propagate synchronous dependency failures before starting the next callback.
- Nested preparation. `static_ancestors` propagates both the async status and the presence of an async deferred request. A parent with only ordinary imports can have a child that prepares a deferred request and a later child that releases it. `schedule_async_importers` uses `__esmAsync` for the connected eager parents and their async dependencies outside the closure. Ready synchronous parents then run in the same job. Each deferred target keeps its state record. `__esmPrepareAsync` registers each gathered promise as an async dependency of the current eager parent, and `__esmAsyncDependency` does the same for ordinary imports of tracked modules. Starting the evaluation before registering the promise allows a synchronous dependency error to abort the walk. An ordinary `import()` that starts a scheduled wrapper uses `dynamic_esm_init_call` for both inline and split output. The hoisted entry forwards the dynamic request flag even on the first call. A synchronous startup failure then rejects the scheduled request, preserving the order of jobs queued by an earlier dependency. Tests cover parent microtasks, startup failure and the Test262 case `async-cycle-dependency-of-deferred-module`.
- Multiple pending dependencies. `schedule_async_importers` also selects eager importers with several async requests including a deferred one. `multiple_async_roots` marks synchronous modules in the deferred closure with multiple async children, then propagates through synchronous importers up to each module with its own top-level `await`. Even a single deferred request to a marked target uses the scheduler. This resumes the importer in the job that completes its last dependency. Two paths to one module can count separately during selection. `__esmCollect` deduplicates roots within a gather and the shared state record prevents duplicate evaluation across requests.
- Shared chunks. `isolate_concurrent_importers` follows the wrapped load dependencies of async hosts and scheduled importers. If a common chunk mixes one of these with eager code, it moves the eager code out before runtime placement. Another entry can then load a dependency without starting the importer or an unrelated member of a manual group. Automatic chunks share a reachability set. A manual group with different entries can need separate eager files.
- The access. A deferred access to a tracked module calls `__esmDefer(init_foo)`, not `init_foo()` (`deferred_init_call_expr`).

A module whose top-level `await` already rejected is complete for the gather step. A later deferred importer can observe `typeof ns` as `"object"`. Reading `ns.x` rethrows the original error. [GatherAsynchronousTransitiveDependencies, step 6](https://tc39.es/proposal-defer-import-eval/#sec-GatherAsynchronousTransitiveDependencies).

The scan checks the order even with `strictExecutionOrder` because it runs before final wrapper placement. In a build that can produce multiple chunks, an external static import after a deferred preparation can run before that preparation starts. The scan keeps the fallback for this case. See [design.md](./design.md#top-level-await).

Tests: `tla_transitive`, `tla_gather_order`, `tla_diamond_evaluates_once`, `tla_error_after_preparation`, `tla_defer_in_closure` and `tla_restored_reexport_helper`. With an `import()` that starts a module before the preparation: `tla_started_before_preparation`, `tla_started_module_throws`, `tla_started_dependency_rejects` and `tla_failure_during_wait`. `cross_chunk_tla` prepares a deferred module in another chunk. `tla_external_after_deferred_import` checks an import of an external module after the deferred import: with `preserveModules`, the build falls back, and in one chunk, it keeps the deferral. The Node test `packages/rolldown/tests/import-defer-fallback.test.ts` checks the fallback of the order rule.

## Init order

In one chunk, `ensure_lazy_module_initialization_order` (`crates/rolldown/src/stages/generate_stage/code_splitting.rs`) moves the init call of a wrapped module before the code of a later module with no wrapper. Without a kept deferral, the position of the call is the first import of the module in chunk order. A build that keeps a deferral uses the start record of the module instead (`js_import_order`, which then skips the deferred records): the import through which a walk of the eager imports from the entry first reaches the module, as the native evaluation does.

- The walk skips the deferred records, because such a record evaluates nothing. Thus a module that only a deferred record reaches before a later module is not a dependency of that later module (fixture `cycle_through_defer_later_import`).
- A start record in a wrapped importer is not a position. It runs inside the start of its importer, so the module needs no move of its own. In a cycle of wrapped modules, only the module that the evaluation enters first has a start record in a module with no wrapper. Its init call runs the other modules of the cycle in native order.
- The first import in chunk order is not always the start. A deferred module comes early in chunk order through its deferred record (`sort_modules`), but its wrapper runs late (fixture `deferred_importer_first_in_chunk`). In a cycle, the first import can be in another module of the cycle (fixture `cycle_eager_import_order`), or in a later module that imports a module of the cycle other than the module that the evaluation enters first (fixture `cycle_member_later_import`).
- A moved call can come just before a call of the same module at the start of the later module (fixture `eager_and_deferred`). The second call does nothing.
- When multiple calls move to the same recipient, placement order can still reflect earlier deferred requests, so the recipient's list is sorted by each target's first visit in `js_import_order`.
- The rule applies only when the build keeps a deferral. A build without `import defer` can also wrap modules, for example an ES module that a `require()` loads and its dependencies. Its output does not change.

Example (fixture `cycle_eager_import_order`): `main.js` imports `b.js`, defers `a.js` and then imports `z.js`, and `a.js` and `b.js` import each other. The call `init_b()` moves from the body of `main.js` to the start of `z.js`. Thus the cycle runs before `z.js`, as in native order.

Tests: `deferred_importer_first_in_chunk`, `cycle_eager_import_order`, `cycle_eager_import_order_long`, `cycle_member_later_import`, `cycle_entry_after_deferred_import` and `cycle_through_defer_later_import`.

## Cycles

A static import cycle can contain a deferred target, also through the deferred record itself: `a.js` defers `d.js`, and `d.js` imports `a.js`.

- Tracked modules. The static readiness graph described above also covers cycles. `__esmDefer` throws a `TypeError` before starting the target when the target or a dependency is still evaluating (spec `ReadyForSyncExecution`). The records keep the cycle root and the ancestor index of spec `InnerModuleEvaluation`, so an error of one member goes to each member of its cycle.
- The init order of a cycle follows the start records (see "Init order").

Tests: `cycle_deferred_read`, `cycle_root_error`, `escape_cycle`, `empty_star_state`, `mutual_defer_failed`, `mutual_defer_read_after`, `mutual_defer_read_in_body` and `placement_cycle`. With top-level `await`: `tla_ancestor_wait`, `tla_cycle_child_wait`, `tla_cycle_cross_edge_wait`, `tla_cycle_export_star_wait`, `tla_cycle_in_sync_part` and `tla_on_stack`. The Node test `packages/rolldown/tests/import-defer-fallback.test.ts` runs a cycle through the deferred record and a cycle that only the deferred import reaches.

## Lazy hosts

A lazy host is the entry chunk of an ES module or dynamically imported CommonJS module of a deferred closure, when that chunk is not a user-defined or an emitted entry (`ChunkGraph::lazy_dynamic_defer_host` in `crates/rolldown/src/chunk_graph.rs`). With `preserveModules`, each such module gets one. Without `preserveModules`, the dynamic entry chunk of an `import()` or an `import.defer()` of the module can be one. Another chunk can load a lazy host for a deferred access, so the load must not run the module:

- `render_wrapped_entry_chunk` (`crates/rolldown/src/utils/chunk/render_chunk_exports.rs`) writes no `init_x()` at the end of the chunk. The importer calls `init_x()` at the first access.
- In `cjs` output, each export of a lazy host is a getter (`render_chunk_exports`), as in a common chunk. `init_x()` assigns the bindings after the load, so a copy (`exports.foo = foo`) keeps `undefined`, also for a `const`. An eager importer reads the bindings through the same exports: it calls `init_x()`, then reads them. The mode of a lazy host stays `Named`, because other chunks import `init_x`, which is not a declared export (`export_mode_module` in `crates/rolldown/src/stages/generate_stage/mod.rs`).
- Each `import()` of the module calls `init_x()` (`rewrite_dynamic_import_of_lazy_module` in `crates/rolldown/src/module_finalizers/mod.rs`). From another chunk, the form is `import('./x.js').then((n) => (n.init_x(), n.x_exports))`. In the same chunk, the form is `Promise.resolve().then(() => (init_x(), x_exports))`. When the module reaches a top-level `await`, the form waits for `init_x()`.
- An ESM chunk that exports a callable `then` would intercept the loader promise before the finalizer can read these bindings. `add_deferred_import_facades` gives such a host one facade that statically re-exports the needed bindings under safe names. The rewritten expressions and chunk metadata point to that facade. An ordinary import still resolves with the target’s eager namespace, whose own `then` participates in promise resolution.
- Thus the chunk exports `init_x` and `x_exports` to each chunk with an `import()` of the module, and `x_deferred` to each chunk with an `import.defer()` of the module (`dynamic_defer_target_exports` in `crates/rolldown/src/stages/generate_stage/compute_cross_chunk_links.rs`). No code reads the namespace of the chunk. The rule that a dynamic entry chunk exports only the exports of its entry does not apply to a lazy host (`dynamic_entry_reads_defer_bindings` in `crates/rolldown/src/stages/generate_stage/dynamic_entry_namespace.rs`). The rule also does not apply to the chunk of a JSON module that `import.defer()` loads. A JSON module has no wrapper and is not a lazy host, but its chunk exports `x_exports` and `x_deferred`. So an `import()` of it in another chunk reads only `x_exports`: `import('./chunk.js').then((n) => n.x_exports)` (fixture `dynamic_json_target_eager_and_deferred`). With `strictExecutionOrder`, the JSON module can have an order wrapper, and its chunk does not always call `init_x()` at load: an entry facade calls it, and a deferred import in the same chunk does not call it. So each `import()` of the module also calls `init_x()`, and the chunk exports `init_x` to the other chunks (fixture `dynamic_json_target_strict_user_entry`).
- No statement of the importer can reference `x_exports`, because that reference imports the chunk statically. Thus `init_entry_point_stmt_info` (`crates/rolldown/src/stages/link_stage/create_exports_for_ecma_modules.rs`) keeps the namespace of each ES module of a closure with an `import()`. `module_namespace_is_referenced` keeps it also for a module with no exports, because the closure wraps such a module as an ES module.

The load of a lazy host runs nothing, also for code outside the bundle. With `preserveModules`, a direct import of the file of a deferred module that is not an entry does not run the module, and its exports stay uninitialized. Native ESM runs the module. This is an accepted difference. The docs of `input` already recommend an entry for each file whose export signatures must stay, instead of `preserveModules` (`packages/rolldown/src/options/docs/input.md`), and a user-defined entry chunk is not a lazy host.

The chunk of a user-defined or an emitted entry runs its entry module when it loads, also when the module is in a closure. When such a chunk exports more than the public exports of its entry, it gets a facade (`preserve_strict_entry_signatures` in `crates/rolldown/src/stages/generate_stage/entry_facades.rs`). Another chunk can import the old chunk for a deferred access (`init_x`, `x_deferred`), and only the facade runs the module (fixture `user_entry_target`).

With `preserveModules`, `generate_chunks` gives a user-defined or emitted ES module in a deferred closure a facade before computing cross-chunk links. Even an unused deferred binding can load the file for side effects, so the split is independent of which internal symbols are exported. The facade keeps the public file name and plugin reference IDs. The common chunk holds the wrapper and live bindings. This includes a module with its own top-level `await`. Starting it on load can prevent its importer from reaching a sibling that releases the wait. Eager importers of the common chunk participate in the init plan even with `strictExecutionOrder` (tests `preserved_entry_eager_import_order`, `lazy_host_init_tla_promise_gate` and `import-defer-entries.test.ts`).

### Init after the import of a host

The host of a deferred ES module is the chunk that holds the module and does not run it at load (`ChunkGraph::deferred_init_host` in `crates/rolldown/src/chunk_graph.rs`): the lazy host of the module, or a common chunk. A common chunk has no tail, so only an init function runs its wrapped modules. An eager importer in another chunk calls `init_x()` in its body.

The imports of a chunk run before its body, so this call runs the module after the later static imports of the importer: `import './x.js'; import './y.js'` runs `y` first. In one chunk, `ensure_lazy_module_initialization_order` moves the call to an earlier module (see "Init order"). Across chunks, `plan_lazy_host_inits` (`crates/rolldown/src/stages/generate_stage/lazy_host_inits.rs`) moves the init to the chunk of the importer, right after one of its imports: the import of the host, or a later import of an earlier module of the importer. The reasons are in [design.md](./design.md#init-after-the-import-of-a-lazy-host).

- `esm` output: `add_lazy_host_init_chunks` adds the init chunks for `inits_by_chunk`. Adjacent synchronous init calls that share the same host, the exact same set of consumer chunks, and the same contiguous order in every consumer within the same `LazyHostInit::after` slot coalesce into one init chunk (`coalesce_adjacent_lazy_host_inits`). Asynchronous (`tla_tainted`) init calls stay in their own init chunks. Each init chunk is a common chunk with no modules; it imports each `init_x` from the host and calls them in order (`import { init_a, init_b } from "./host.js"; init_a(); init_b();`, or `await init_x();` for a top-level await module in `render_lazy_host_init_call` in `crates/rolldown/src/ecmascript/format/esm.rs`). Each consumer chunk imports the init chunk right after `LazyHostInit::after`, in `static_imports`, `cross_chunk_imports` and `imports_from_other_chunks`. The init chunks after one import keep the order of the imports of the importer. Chunks that initialize the same run share its init chunk.
  - The plan runs after the export modes and before the chunk names. Thus the names, `renderChunk`, `augmentChunkHash`, the hashes and the minifier handle the init chunk as any other chunk, and the `imports` of each importer list it. The init chunk has no source map, because no part of its code has one (`SourceJoiner`). A chunk that only re-exports also has no map.
  - The name of the init chunk is the name of the host with `.init` (`name_lazy_host_init_chunks`): `x.init.js`, or `x.init-[hash].js`. A common chunk takes its name from its last module, so the init chunk of a common host takes the name of its last deferred module instead (the naming in `crates/rolldown/src/stages/generate_stage/mod.rs`). Without `preserveModules`, the init chunk uses the file name template of the host, so its file is next to the host. With `preserveModules`, the init chunk has no module, so its file is in the folder of the generated chunks: `_virtual/lib/x.init.js` for `lib/x.js`.
  - The init chunk is last in `sorted_chunk_idx_vec`. Thus the chunk of a source file `x.init.js` keeps its name, and the init chunk gets a number: `x2.init.js`. The init chunk also does not take the name of an emitted asset, an emitted prebuilt chunk or a chunk with a `fileName`, in any letter case (`lazy_host_init_reserved_names`, `avoid_reserved_names`). A name with a hash does not change.
- `cjs` output: the chunk calls the init of each module right after the `require()` that the init follows: `require_x.init_x();` (`LazyHostInits::inits_after` and `init_export_name`). No init chunk exists.
- The importer then does not call `init_x()` in its body (`LazyHostInits::moved_calls` in `crates/rolldown/src/chunk_graph.rs`).

The init now runs before the body of the chunk. Thus the plan takes an importer only when each step that native ESM runs before the module also runs before the init:

- Only the first module of the chunk body that runs code takes part. A wrapped importer calls `init_x()` in its own init function, and a deferred-only importer has no call.
- Each earlier import of the importer must run while the chunk loads (`import_load_step`). The init follows the import of the host. When the import of an earlier module is a chunk after the host in `static_imports`, the init follows the last such import (`lazy_host_to_init`). For example, `a1.js` and `a2.js` are deferred modules of one common host, and `w.js` is in another chunk. In `import './a1.js'; import './w.js'; import './a2.js'`, the init of `a2` follows the import of `w`. When that last import is an external module, the plan stops. An external module, a module with no wrapper in another chunk, a wrapped module whose entry chunk runs it at load (`runs_by_tail`), and a deferred module that its common chunk runs at load (see "Run at load") run at load. A bare `import './w.js'` keeps no statement. The walk still counts such an import when its module is in `load_dependencies` and has no wrapper (`unkept_import_load_step`), in the plan and in the declined inits. An import that runs code in the body of the chunk stops the plan for the later hosts of the importer:
  - a module of the same chunk;
  - in `cjs` output, a CommonJS module whose file exports a `default` getter: the first read of `default` in the body runs the module;
  - a module that the importer initializes through a module with no wrapper, for example an import of `foo` from a barrel with no side effects (`init_obligation_targets`);
  - a deferred import of a module with top-level await: the body prepares it with `__esmGather` (`deferred_import_has_preparation`);
  - an excluded statement whose init function calls the init functions that it forwards to (`transitive_init_targets`).
- A later static import can run new code at load, or an earlier import of a split group member can suspend at top-level `await`. `precompute_chunk_load_facts` precomputes `runs_only_declarations`, `runs_code_at_load`, `can_suspend_at_load`, and `loads_split_async_group` once per build via reverse BFS over live `reverse_static_imports`, and `summarize_chunk_load` computes `ChunkLoadSummary` (`chunk_positions`, `reaches_self`, `first_split_async_pos`, and `last_new_code_pos`) in one forward pass per importing chunk so every `lazy_host_to_init` lookup is O(1). Earlier static imports that neither reach the importing chunk nor suspend at top-level `await` complete synchronously before later imports run, so their reachable subgraphs do not force an init chunk when only re-imported through a later declaration-only chunk. Suspending chunks (`can_suspend_at_load`, including ESM chunks that statically reach an external module) are never marked synchronously loaded, so a later import reaching one still updates `last_new_code_pos` and preserves earlier sibling init boundaries, while async-only placement (`first_split_async_pos <= position`) stays scoped to `ChunkGraph::split_async_group_chunks`. A no-op wrapped module (`init_is_noop`) needs no init chunk and does not stop the plan.
- The host does not import the chunk of the importer, directly or through other chunks (`ChunkLoadSummary::reaches_self`). In such a cycle, the module can read bindings of the chunk before its body runs.
- With `strictExecutionOrder`, the plan runs only with `preserveModules`. Without `preserveModules`, a module of a common chunk runs only when an init function calls it, so the order wrappers already call `init_x()` in the order of the imports. With `preserveModules`, each file calls the init function of its own module at load, so an importer with an order wrapper also runs when its chunk loads. That importer keeps its call: in a cycle, another module can call its init function before its chunk imports the init chunk.
- With `strictExecutionOrder`, a common chunk that holds a dynamic-only entry module is not a host (`LazyHostInitPlanner::init_host`). With `preserveModules`, the order wrappers move such an entry into a common chunk, for example a dynamic entry that another file also imports statically (`collapse_carries_trigger`). That chunk does not run the module at load, also without `import defer` (see the known gaps below). An init after its import would fix the order only with the option on, and it adds an init chunk also where the order wrappers already give the native order.
- The plan does not run in dev mode, with `inlineChunks`, or for `iife` and `umd` output. With [`inlineChunks`](../inline-common-chunks/implementation.md#deferred-imports), strict execution order already places the eager calls. Every copy registers the same record ID, so the first eager import or deferred access runs the shared initializer once. `iife` and `umd` output have no lazy host.

#### Declined inits

When the first two rules decline an importer, its call stays in the body, after each import of the chunk. When a static import of the chunk after the place of the init runs code at load, that code then runs before the module, and native ESM runs it after the module. The build without `import defer` runs the module when the chunk loads the chunk of the module, so before that code. Thus the chunk initializes such a module at the place of the plan anyway (`LazyHostInitPlanner::add_declined_inits`): right after the import of the host, or after the last earlier import of the importer that runs at load. Where the plan cannot give the native order, this init keeps the order of the build without `import defer`:

- Each module of the body takes part, also after the first one.
- An import through a module with no wrapper (a barrel) initializes the modules behind the barrel (`init_obligation_targets`). Each of these modules takes part as a direct import does. The load step of such an import is the step of the chunk of the barrel (`chunk_load_step`).
- Some code stays in the body only because of `import defer`: the call of a deferred module in another chunk that gets no init, and the preparation of a deferred import (`__esmGather`). The build without `import defer` runs that module when the chunk loads its chunk. An init at or after the import of that chunk then runs the other module first, in the opposite order. Thus the chunk adds only the declined inits that come before the first such import (the limit): within the same importer the limit uses the stayed module's effective position (after earlier imports of that importer), while across distinct importers it uses the raw `static_imports` position whenever the stayed import statement itself can execute before the candidate's import statement in a native ESM depth-first walk from any root of the chunk (`mark_non_leaf_blocked_candidates`, streaming each non-leaf root that can reach a newly stayed statement once per pass across tree-shaken barrel modules—skipping unrelated subgraphs, propagating newly blocked candidates within the sweep, and stopping once remaining eligible candidates are visited—so unfinished ancestors constrain descendants only for statements at or before the active import statement). Tentative declined candidates never suppress constraints from earlier reachable importers, and blocked candidates join the stayed set until a fixed point is reached. When the chunk does not import the chunk of such a module, its raw position is the start of `static_imports`, and the chunk adds no declined init constrained by it.
- An init of the plan, or an earlier declined init of the same module, already runs the module at load. Then the module gets no second init.

Example (fixture `lazy_host_init_earlier_barrel`): `b.js` imports `foo` from a barrel with no side effects, then the lazy host `a.js`, then `y.js`. The barrel re-exports `foo` from the deferred module `z.js`. The import of the barrel stops the plan, because `b.js` calls `init_z()` in its body. The chunk of `b.js` initializes `z.js` after its import of `z.js`, then `a.js` after its import of `a.js`: `z`, `a`, `y`, as native ESM and the build without `import defer` run them.

Known gaps:

- A declined init gives the order of the build without `import defer`, not the native order: the code that stops the plan runs after the module. For example, in `cjs` output, a CommonJS module whose file exports a `default` getter runs in the body of its importer. In `import x from './x.cjs'; import './a.js'; import './y.js'`, native ESM runs `x`, `a`, `y`, and the output runs `a`, `y`, `x`, as the build without `import defer` does (fixture `lazy_host_init_earlier_commonjs`).
- When neither the plan nor a declined init takes an importer, the importer still calls `init_x()` in its body, after its later static imports. The declined inits stop at the limit (see "Declined inits"). A fallback must keep the order and the async steps of the other imports.
- The rules do not check if the module of an earlier import already ran. Such an import still stops the plan, for example a barrel import of a module that another chunk already initialized.
- The split of a common host (below) moves only the modules after its first deferred module in execution order. When the first importer in execution order imports `w.js` before `a.js`, `w.js` stays in the host and runs at its load, also for a later importer that imports `a.js` first. The build without `import defer` has the same order, because a common chunk runs its modules in one order for all importers.
- With `strictExecutionOrder` and `preserveModules`, the order wrappers can turn a dynamic entry into a common chunk (`collapse_carries_trigger` in `crates/rolldown/src/stages/generate_stage/order_wrapping.rs`). That chunk does not run the module at load, so its eager importers in other files run it after their later static imports. This also occurs without `import defer`, so the plan does not take such a host.
- An asset that a plugin emits after the chunks get their names, for example in `renderChunk`, can get the name of the init chunk, as for any other chunk.
- The importer keeps its import of `init_x` from the host, though it does not call `init_x`. The default `minify: 'dce-only'` and the minifier remove the import. With `minify: false`, the import stays.

Tests:

- `preserve_modules_cjs_exports` (`cjs` output: the getters of a lazy host, and of a module in its closure that an eager importer also imports).
- `lazy_host_init_order`: the init right after the import of the host, with a `cjs` variant.
- `lazy_host_init_shared_host`: without `preserveModules`, two chunks share one init chunk.
- `lazy_host_init_name_collision`: the chunk of the source file `a.init.js` keeps its name, and the init chunk is `a2.init.js`.
- `lazy_host_init_earlier_module`: without `preserveModules`, an earlier import of a module of the same chunk moves that module to a new common chunk, and the plan takes the importer. With `preserveModules`, the plan takes the importer with no split. With a `cjs` variant.
- `lazy_host_init_common_chunk`: a deferred module in a common chunk, with a `cjs` variant.
- `lazy_host_init_mixed_common_chunk`: two deferred modules and a module that runs at load in one common chunk. The host splits, and the init of the second deferred module follows the import of the moved module. The test also loads the chunk of a deferred-only importer first, in a new process. With a `cjs` variant.
- `lazy_host_init_earlier_commonjs`: an earlier import of a CommonJS module. In `esm` output, its file runs it at load, so the plan takes the importer. In `cjs` output, a `default` getter runs it in the body, so the plan stops, and the declined init runs `a` before `y`.
- `lazy_host_init_earlier_barrel`: an earlier import through a barrel with no side effects stops the plan, and the declined inits run `z`, then `a`.
- `lazy_host_init_earlier_deferred_tla`: the earlier deferred preparation starts before the two eager siblings, and all three start before the importer waits.
- `lazy_host_init_after_side_effect_import`: `import './w.js'` keeps no statement, and the init of a later deferred module still comes after the import of the chunk of `w.js`.
- `lazy_host_run_at_load_tla`, `lazy_host_run_at_load_interleaved` and `lazy_host_run_at_load_module_id` cover a common host that cannot split because a later module has top-level `await`, because a second deferred module comes between two later modules, or because of `chunkModulesOrder: 'moduleId'`. The host runs the deferred modules at load. In `lazy_host_run_at_load_group`, the async host splits before runtime placement so a sibling can start while the deferred module waits.
- `lazy_host_deferred_first`, `lazy_host_failed_first`, `dynamic_failed_then_deferred` and `failed_then_eager`: a deferred access and an `import()` of a lazy host that throws give the same error, in both orders. The load of the lazy host does not throw.
- `cross_chunk_static_access`, `cross_chunk_reexport_star` and `user_entry_target`: a deferred access to a module in another chunk, through a star barrel, and to a user-defined entry.
- Programmatic Rust tests in `crates/rolldown/tests/rolldown/topics/import_defer/mod.rs` (`lazy_host_init_coalesce`, `lazy_host_init_coalesce_boundaries`, `lazy_host_init_coalesce_tla`, `lazy_host_init_already_loaded`, `lazy_host_init_noop_skip`, `lazy_host_init_tla_promise_gate`, `lazy_host_init_tla_setup_before_feature`, `lazy_host_init_declined_limit`, `lazy_host_init_declined_later_importer`, `lazy_host_init_declined_prereq_setup_and_siblings`, `lazy_host_init_declined_ancestor_stmt_order` and `lazy_host_init_external_tla`): coalescing adjacent synchronous init calls with the same host and consumers, keeping different orders / consumer subsets / top-level await calls separate, skipping init chunks when later declaration-only imports only reach already synchronously completed chunks (preserving intra-importer order, fixed-point stayed-in-body filtering, and intra-chunk root-reachability limits in `add_declined_inits`), skipping `init_is_noop` wrappers, preserving sibling init boundaries when a later import reaches a suspending top-level `await` or ESM external dependency (promise gate), and keeping feature initialization after synchronous setup (both entry-local and shared) when an earlier startup chunk has top-level `await`.
- The Node test `topics/import-defer/lazy-host-init-chunk`: a plugin asset with the name of the init chunk keeps its name and content, and `renderChunk`, `augmentChunkHash` and the `imports` of the importer show the init chunk.

### Split before a deferred import

Only the first module of the chunk body takes part in the plan, because an init before the body also runs before each earlier module of the body. In `import './x.js'; import './a.js'; import './y.js'`, native ESM runs `x`, `a`, `y`. When `x` is in the chunk of the importer and `a` is a deferred module in another chunk, the chunk runs `y` at load, then `x` and `init_a()` in its body: `y`, `x`, `a`. An init right after the import of the host gives `a`, `y`, `x`.

`split_modules_before_deferred_imports` (`crates/rolldown/src/stages/generate_stage/lazy_host_inits.rs`) moves the modules of the body before the importer to a new common chunk, with the bits of the old chunk. The chunk imports the new chunk at its first import of them. Thus the importer is the first module of the body, and the plan initializes `a` right after the import of its host: `x`, `a`, `y`. The split runs in `generate_chunks` (`crates/rolldown/src/stages/generate_stage/code_splitting.rs`), after the modules get their chunks. It runs before `merge_external_import_symbols`, which groups the symbols by chunk, and before the chunk modules are sorted.

The importer is the first module of the body, in execution order, with a kept eager import of a deferred module in another chunk (`first_deferred_import_host`). The moved modules are the modules of the body before the importer. A bare `import './x.js'` keeps no statement, so the scan reads the kept records from `load_dependencies`. A chunk splits only when the moved modules cannot read the chunk at load, and when they keep their order among the other imports of the chunk (`modules_before_deferred_import`):

- Each moved module has no top-level await and uses no runtime helper. It has no dynamic import of a module of the chunk, and it imports no module of the chunk that stays.
- No moved module is in `merged_emitted_entries` or `common_chunk_exported_facade_chunk_namespace` of the chunk.
- The importer has no top-level await.
- Each import of the importer before the host runs at load after the split: a moved module, an external module, or a module with no wrapper in another chunk. A deferred import of a module with top-level await before the host stops the split, as it stops the plan.
- A later import of the importer runs code at load: an import of an external module, or of a chunk that is not the host. A later import of a module of the chunk needs no split, because `ensure_lazy_module_initialization_order` already moves `init_a()` before that module.
- The walk of the import ranks (`chunk_import_ranks`) keeps the order (`split_keeps_import_order`). The check walks the chunk with the moved modules in the new chunk. The walk must visit the moved modules as one block, and these modules must lead to all moved modules. When an earlier import of the importer moves, the new chunk must come before the host. In a common chunk, the walk must visit each module that stays, because the chunk otherwise sorts its imports only by execution order.

#### Split of a common host

A common host can also hold a module `w.js` that runs at load, for example an eager import of a deferred-only importer `r.js`. The host then runs `w` when it loads, before the init after the import of the host. In `import './a.js'; import './w.js'`, native ESM runs `a` first. Thus a common host first gives up the modules that run at load and come after its first deferred module in execution order (`modules_after_deferred_modules`). Only a deferred module with an eager importer in another chunk counts (`deferred_modules_with_eager_importers`). This split runs before the split of the importers, so that they see the final chunk of each module. The moved modules go to a new common chunk with the bits of the host. The importers load the new chunk at their first import of its modules, so `b.js` runs `a`, then `w`. A deferred-only importer loads both chunks and runs only `w`. The runtime module and the deferred modules stay. The earlier modules also stay: the host runs them at load, before `a`, in the order of the build without `import defer`. The host splits only when the move keeps the load of each part:

- The host is not the chunk of a code splitting group, and `experimental.chunkModulesOrder` is not `'module-id'`.
- Each later deferred module of the host comes before all moved modules or after all of them, in execution order. The importers load the new chunk at one place, so no init can run between two moved modules.
- No module that stays imports a moved module. Else the host loads the new chunk.
- No dynamic import goes from one part to the other.
- The moved modules have no top-level await, and the chunk does not keep their exports for a facade (`merged_emitted_entries`, `common_chunk_exported_facade_chunk_namespace`).

A second deferred module of the host can come after `w.js` in the imports of `b.js`: `import './a.js'; import './w.js'; import './a2.js'`. Its init then follows the import of the new chunk (see "Init after the import of a host").

#### Run at load

A host that does not split still runs `w` at load, before the init of `a`. Thus the host runs `a` at load too, at its place: the finalizer adds `init_a();` right after the wrapper of `a`, or `await init_a();` when `a` reaches a top-level `await` (`ChunkGraph::deferred_modules_run_at_load`, and the finalizer in `crates/rolldown/src/module_finalizers/impl_visit_mut.rs`). The build without `import defer` runs `a` at the same place, so each importer gets the order of that build. In the shapes of the conditions above, that order is also the native order. A deferred-only importer that loads the host then also runs `a` at load, as the build without `import defer` does.

- With multiple eager entries and manual groups, the linker also wraps synchronous siblings requested after an eager path to a deferred module. An entry requesting `a` then `last` and another requesting `last` then `a` can call both initializers in their own order while their code stays in one file. An ordinary `import()` from a sibling retains its own evaluation boundary. If an eager sibling or one of its static dependencies uses module-level `arguments` or direct eval, its own body stays in a module-level arrow wrapper. Concatenating it into a hoisted function would introduce an `arguments` binding.
- For a manual group, `plan_grouped_run_at_load` walks the eager dependencies of each entry in evaluation order. If every walk that evaluates the deferred module has already evaluated all unwrapped members of the group, the eager importer can run its init. Entries that only defer it can then load the same group without evaluating it.
- If a global init would still run in an entry that defers the target or needs it later, the planner can split the remaining eager members into separate chunks. It warns once for the group. This fallback keeps the deferred members together and gives native ESM separate evaluation boundaries for asynchronous siblings. A later eager init then starts in its own chunk while an earlier dependency is suspended. The planner walks reverse static chunk imports from the split async members so an intermediate chunk that waits for one has the same effect as a direct import. Facades, dynamic edges and cycles that depend on the original placement keep their existing layout.
- Only a deferred module with an eager importer in another chunk, and with a later module of the host that runs at load in execution order, runs at load. A deferred module after the last such module keeps its init after the import of the host.
- Such a module has no host (`ChunkGraph::deferred_init_host`), so the plan adds no init for it. Its importers keep their calls, which do nothing after the first call. The plan counts its import as an import that runs at load (`chunk_load_step`).
- Only a common chunk takes part. The split of a common host does not change a lazy host either.
- The declarations of an `import.defer()` target can move before the other modules of the chunk. The init call of such a module then stays at its old place (see "Declarations before the first call").

#### Limits of both splits

`move_modules_to_new_common_chunk` does both splits. The old chunk keeps the runtime helpers of its other modules, and it also keeps `ExportAll`, which the chunk optimizer adds for the namespace of an eliminated facade.

The splits do not run with `strictExecutionOrder`, `preserveModules`, dev mode, `inlineChunks` or `codeSplitting: false`, or for `iife` and `umd` output. With `preserveModules`, each module already has its own file. With `experimental.chunkModulesOrder: 'module-id'`, a common host ordinarily keeps its modules and runs its deferred modules at load (see "Run at load"). The conflicting shared group fallback above can still give its eager members independent files. The eager entry walks determine which of its deferred modules run at load. The split of an importer chunk also skips a chunk that holds the runtime module, and an entry facade, whose entry module is in another chunk. Each new chunk adds a file to the output, only in a build with `import defer`.

## `import.defer()`

`import.defer('./x.js')` gives a promise for the deferred namespace object of `x.js`. The call loads the chunk of `x.js` and evaluates nothing. When the closure of `x.js` reaches a top-level `await`, the promise first waits for the modules with top-level `await`, as a static deferred import does (see "Top-level await").

- The pre-processor lowers a call to `import()`, with a warning, when the specifier is not a string literal or a template literal with no expressions (`NonStaticSpecifier` in `crates/rolldown/src/utils/tweak_ast_for_scanning.rs`). The bundler does not know the target of such a call, so it cannot wrap a closure for it. The pre-processor also lowers a call with a `/* @vite-ignore */` comment, with a warning (`IgnoredByComment`). The scanner adds no import record for such a call (`is_import_expr_ignored_by_comment`), so the build cannot defer its module either.
- Before these checks, the pre-processor splits `import.defer(c ? 'a' : 'b')` into `c ? import.defer('a') : import.defer('b')`, as it does for `import()`. Each call keeps the phase, so the checks above apply to each call. A call with a `/* @vite-ignore */` comment is not split.
- `builtin:vite-dynamic-import-vars` detects `import.defer(...)` in its fast pre-check (`has_dynamic_import`), skips `import.source(...)`, and forwards deferred variable dynamic imports to `import.meta.glob(..., { phase: "defer" })` (combining with `query`, `import`, and `with` options when present).
- `builtin:vite-import-glob` handles `phase: "defer"` by emitting `() => import.defer(...)` for lazy globs and `import defer * as ...` for `eager: true` globs (rejecting named `import` with `eager: true` and `phase: "defer"`).
- The finalizer removes the phase from each import expression (`crates/rolldown/src/module_finalizers/impl_visit_mut.rs`). A call that the build keeps gets a new form (see below). In a build that falls back, each call becomes `import()`.
- `wrap_import_defer_closures` (`crates/rolldown/src/stages/link_stage/wrapping.rs`) takes the bundled target of each call as the target of a closure, as for the static form, and sets `dynamic_defer_target` (`crates/rolldown/src/types/linking_metadata.rs`). `track_import_defer_modules` also follows these records. A JSON target loses its wrapper later (see "Link stage"), so the call gives its deferred namespace object with no init call.
- A CommonJS target exports `require_x` from its implementation. `deferred_cjs_proxy` passes it to `__cjsNamespace` with the dynamic importer's interop mode. `__deferCJS` returns the same deferred object as a static import in that mode. An ordinary `import()` of a lazy factory chunk calls the factory and passes the result to `__toESM`. An ordinary `import()` of a public entry can still load its original file. Chunk metadata follows the file the finalizer actually imports (`deferred_import_chunk`).
- `create_exports_for_ecma_modules` keeps `x_deferred` for each ES module target, because the form of the call reads it. `reference_needed_symbols` adds `__esmGatherDynamic` when the target reaches a top-level `await`.
- `plan_grouped_dynamic_imports` (`crates/rolldown/src/stages/generate_stage/order_wrapping.rs`) reads no phase, so it can also take an `await import.defer()`. It takes only a target with no wrapper (`is_order_wrap_eligible`), and of the targets of a call, only a JSON target has no wrapper. The plan gives the JSON module an order wrapper and removes the facade chunk of the target. The call gets the form for the same chunk (`(async () => x_deferred)()`), so the wrapper runs at the first access, through `x_deferred`. A check of the phase gives the same results, but it keeps the facade chunk.
- The form of the call (`rewrite_dynamic_import_of_defer_target` in `crates/rolldown/src/module_finalizers/mod.rs`):
  - In the same chunk, and with `codeSplitting: false`: `(async () => x_deferred)()`.
  - In another chunk: `(async (n) => (n = await import('./x.js'), n.x_deferred))()`. In `cjs` output, `require()` loads the chunk: `(n = (await 0, require('./x.js')), n.x_deferred)`. The chunk of the target exports `x_deferred` (see "Lazy hosts").
  - With a preparation, the function runs `__esmGatherDynamic(init_x) || await __esmGatherDynamic()`. Each gathered root returns its own evaluation promise. A synchronous failure inside one root rejects that promise and later roots still start. A target with its own top-level `await` is a single root, and a synchronous dependency failure stops the walk inside it. [ContinueDynamicImport](https://tc39.es/proposal-defer-import-eval/#sec-ContinueDynamicImport).
- Each call and each static deferred import of `x.js` give the same object, `x_deferred` (fixture `dynamic_identity`). The key `then` of the object is absent (see "Link stage"), so the promise does not evaluate the module when it resolves with the object.

### Declarations before the first call

In the same chunk, the call reads `x_deferred` when it runs. An earlier module of the chunk can call `import.defer()` before the code of `x.js` runs. A callback can also read the namespace during a pause at a top-level `await`. Without a move, the call reads `undefined`, or the read reaches a namespace object of the closure that does not exist yet.

A static deferred namespace is also observable before its importer runs when another member of an eager cycle calls a hoisted function. Its namespace must exist when that call runs, while the target body stays lazy. An import cycle has this problem for each wrapped module, so `reachable_since` covers this case (see [module-execution-order](../linking/module-execution-order/implementation.md#modules-that-an-earlier-module-can-reach)).

Thus `plan_declarations` (`crates/rolldown/src/stages/generate_stage/place_declarations.rs`) puts the code of each target, and of its static closure in that chunk, before the first module of the chunk that runs code at its place:

- Only a module whose code has only declarations moves: a module with an init wrapper, a CommonJS module, or a JSON module (`unwrap_json_module`). Thus the move does not change when a module evaluates.
- The earliest call can come from a module that invokes a hoisted function in a cycle. The position of the module containing the `import.defer()` expression therefore gives no lower bound on the call.
- The plan runs before `finalize_modules`, and `place_declarations` applies it after `finalize_modules`. The order analyses and the finalizers read the order of a chunk as the order of execution.

A module that its common chunk runs at load (see "Run at load") has an init call after its wrapper. When such a module moves, its call stays at its old place: the last module before it that keeps its place runs the call at the end of its code (`ChunkGraph::run_at_load_anchors`, and the finalizer in `crates/rolldown/src/module_finalizers/impl_visit_mut.rs`). When no such module exists, the module does not move. Without the anchor, the call moves with the declarations, and the module runs before the modules that came before it in the chunk (fixtures `dynamic_same_chunk_call_before_target` and `dynamic_same_chunk_top_level_await`).

Tests:

- `dynamic_same_chunk`, `dynamic_cross_chunk`, `dynamic_identity`, `dynamic_unused_result`, `dynamic_eager_and_deferred` and `dynamic_failed_before_defer`: the two forms of the call, the identity of the namespace, a call whose result no code reads, an eager import and a call of one module, and a call after a failed evaluation.
- `dynamic_same_chunk_call_before_target`, `dynamic_same_chunk_read_during_tla` and `dynamic_same_chunk_top_level_await`: the declarations before the first call.
- `dynamic_tla_same_chunk`, `dynamic_tla_cross_chunk` and `dynamic_tla_failed_before`: the preparation of a target that reaches a top-level `await`. `dynamic_eager_tla`: an eager `import()` of such a target, whose chunk does not run it at load.
- `dynamic_json_target`, `dynamic_json_target_eager_and_deferred` and `dynamic_json_target_strict_user_entry`: JSON targets.
- `preserve_modules` and `user_entry_dynamic_target`: a call with `preserveModules`, and a call of a user-defined entry.
- `non_literal_specifier` and `vite_ignore_specifier`: the warnings for a specifier that is not static and for a call with a `/* @vite-ignore */` comment.
- `dynamic_conditional_specifier`: a call with a conditional specifier defers the module of the branch that runs.
- The Node test `packages/rolldown/tests/import-defer-fallback.test.ts`: retention of the phase and import options of external dynamic requests in script output. Bundled CommonJS targets are tested in `behaviors/import-defer-evaluation.test.ts`.
- The test262 tests in `language/expressions/dynamic-import/import-defer` (`crates/rolldown/tests/integration/test262.rs`).

## External modules

The rules depend on the output format. `deferred_closures` (`crates/rolldown/src/utils/import_defer_fallback.rs`) checks them before the link stage, and a build that breaks a rule falls back (see "Whole-build fallback"). Two kinds of external module do not count, because their early evaluation is not observable:

- a builtin module (`is_node_like_builtin` in `crates/rolldown_utils/src/node_builtin.rs`);
- an external module with no side effects, for example with `treeshake.moduleSideEffects: false`.

The reasons for the rules are in [design.md](./design.md#external-modules).

### `cjs` output

- A module of a closure loads each external module at the place of its import, in its init (`loads_externals_lazily` in `crates/rolldown/src/module_finalizers/mod.rs`):
  - An import becomes `var import_ext = require("ext")`, or `__toESMCached("ext", require("ext"))` when the import needs the interop helper (`lazy_external_import_stmt`). The link stage declares `import_ext` (`reference_needed_symbols`), and binds each import of the module to it (`match_external_import` in `crates/rolldown/src/stages/link_stage/bind_imports_and_exports.rs`).
  - `export * from 'ext'` becomes `__reExport(x_exports, require("ext"))` at its place (`cjs_external_re_export_stmt`).
  - The chunk has no `require()` of these external modules at its top: `is_lazy_external_import` (`crates/rolldown/src/stages/generate_stage/compute_cross_chunk_links.rs`) leaves them out of the imports of the chunk.
- `import defer * as ns from 'ext'` gets a deferred namespace over `__toESMCached("ext", require("ext"))` (`create_deferred_cjs_namespaces` in `crates/rolldown/src/stages/link_stage/wrapping.rs`, and `deferred_cjs_import_decl` in the finalizer). The first access loads the external module.
- `import.defer('ext')` becomes `(async () => __deferNsCached("ext", () => __toESMCached("ext", require("ext"))))()`, but only with `output.dynamicImportInCjs: false`. With `dynamicImportInCjs: true` (the default), the call keeps the native `import()` of the build with the option off, with an `UNSUPPORTED_FEATURE` warning (`lowered_external_dynamic_defer_imports`). A call with a second argument also keeps `import()`, because `require()` cannot carry import attributes. The module then evaluates when it loads.
- `__toESMCached` and `__deferNsCached` give one object for each external module and interop mode, also across chunks (see [runtime-helpers](../runtime-helpers/implementation.md)). `mark_lazy_namespace_externals` (`crates/rolldown/src/stages/link_stage/patch_module_dependencies.rs`) sets `has_lazy_namespace_load` on each external module that a module of a closure loads lazily with the interop helper. The binding of such an external module in the imports of a chunk then also uses `__toESMCached` (`render_cjs_chunk_imports` in `crates/rolldown/src/ecmascript/format/cjs.rs`). Thus an eager import and a lazy load give one namespace object.
- The output file of an entry module loads the external modules of its `export *` chain when the file loads (`render_chunk_exports`: `var ext = require("ext")` and a copy of the keys of `ext`). Thus the build falls back when a module of a closure can be such an entry module:
  - with `preserveModules`;
  - as an entry point: user-defined, emitted, or the target of an `import()` or `import.defer()` call.

  The check does not know the chunks, so it also counts an entry module that gets an entry facade.

### `esm` output

- A native deferred request and an eager request of the same external share its identity but have separate positions in the import list (#12294). For `import defer * as ns from 'x'; import 'y'; import 'x'`, the async dependencies of `x` start before `y`, and the synchronous body of `x` runs at the eager import. `chunk_import_ranks` records both positions. Only mixed requests need a second `StaticImport::DeferredExternal` slot. The chunk metadata still lists the external once, at its first request.
- The output keeps `import defer * as ns from 'ext'` and `import.defer('ext')`. `render_named_imports` (`crates/rolldown/src/ecmascript/format/esm.rs`) renders a deferred namespace import as its own `import defer` declaration. The chunk renders a bare `import "ext"` for the side effects of the external module only when a module of the chunk has an eager import of it (`has_evaluation_phase_import`). The finalizer sets the phase of an `import.defer()` call of an external module (`try_rewrite_import_expression`).
- An unused `import defer * as ns from 'ext'` still runs any top-level `await` of `ext` in native ESM. When `ext` has side effects (or tree shaking is off), `handle_include_module` (`include_statements.rs`) marks its binding as used so `render_named_imports` keeps `import defer * as ns from "ext"` and `deconflict_chunk_symbols` reserves its name, and `render_chunks.rs` (`has_external_phase_import`) sets `invalid_import_side_effects` so the minifier (`dce-only` and `minify: true`) does not remove the unused declaration. When `ext` is side-effect free and tree shaking is on, the unused import leaves the output.
- The chunk imports each external module at its start. For an eager import or re-export in a deferred closure, `initial_external_imports` intersects the leading eager external requests of all entries. If the external is in that intersection, even the first entry to load the host already requested the external. The check uses the resolved module identity (including attributes) and stops at the first bundled, deferred or source phase request.

### `iife` and `umd` output

The output gets each static external as a global or as a wrapper argument. A module in a deferred closure can use an external that the entry already eagerly imports at the start (`initial_external_imports`). Direct `import defer` of an observable external and other early static loads still trigger the fallback. Dynamic external imports use the native loader, so `import.defer()` keeps its phase, path mapping and attributes. As in ESM, the host must support that syntax. A separate unsupported static request still lowers all deferred imports in the build.

### Limits

- In `esm` output the scan cannot prove which entries load each chunk. A later eager request, or an eager request in only one of several entries, still falls back.
- In `cjs` output, `require()` throws for an ES module with top-level `await` (`ERR_REQUIRE_ASYNC_MODULE`). Thus a static deferred import of such a module, and an import of it in a module of a closure, throw at the first access. The build with the option off also loads these modules with `require()`, and throws when the chunk loads.

Tests:

- `cjs` output: `external_cjs`, `external_cjs_cache_key`, `external_cjs_cross_chunk_identity`, `external_cjs_cross_chunk_observer`, `external_cjs_dynamic_import`, `external_cjs_eager_and_deferred`, `external_cjs_shared_namespace`, `transitive_cjs`, `transitive_cjs_barrel`, `transitive_cjs_dynamic`, `transitive_cjs_identity` and `transitive_cjs_namespace_reexport`.
- `esm` output: `external_esm_preserve`, `transitive_esm_builtin` and `transitive_esm_pure_external`.
- The fallbacks: `external_iife_umd`, `transitive_external_fallback`, and the Node test `packages/rolldown/tests/import-defer-fallback.test.ts` (each format, and the `export *` rule of `cjs` output).

## Deferred groups

In `esm` output, a deferred group is a root and its private members. Only the root keeps its init wrapper. The body of each member runs in the wrapper of the root, in the order of evaluation. Each member keeps its top-level declarations (hoisted functions, the namespace object and the `var` list) at the top level of the chunk. The reasons are in [design.md](./design.md#deferred-groups).

Before (fixture `topics/import_defer/timing_star_target`, shortened):

```js
// a.js
var a;
function init_a() {
  return (init_a = __esmMin(() => {
    a = { value: 1 };
  }))();
}
// barrel.js
function init_barrel() {
  return (init_barrel = __esmMin(() => {
    init_a();
    init_b();
  }))();
}
// first.js
function read() {
  return a.value;
}
function init_first() {
  return (init_first = __esmMin(() => {
    init_barrel();
  }))();
}
```

After:

```js
// a.js
var a;
// first.js
function read() {
  return a.value;
}
function init_first() {
  return (init_first = __esmMin(() => {
    // a.js
    a = { value: 1 };
    // barrel.js
    init_b();
  }))();
}
```

`b.js` keeps its wrapper, because the closure of another root also contains it.

### Membership: `crates/rolldown/src/stages/generate_stage/deferred_groups.rs`

`GenerateStage::group_deferred_modules` runs after `commit_cross_chunk_links` (which writes the chunk exports), `ensure_lazy_module_initialization_order` and `plan_declarations` (which sets the anchors), and before `finalize_modules`.

1. Guards. No groups if `importDefer` is off, or with these conditions: a format other than ESM, strict execution order, dev mode, `profilerNames`, inline common chunks. Only `render_esm` renders the groups.
2. Groupable module: in a chunk, included, `wrapped_by_import_defer`, `WrapKind::Esm`, has a `wrapper_ref`, no top-level await, keeps its wrapper if it owns a state record (`import_defer_tracked_deps`, see the next step), not a `dynamic_defer_target`, not the runtime. Also not in `ChunkGraph::deferred_modules_run_at_load`, and not an anchor (a value of `ChunkGraph::run_at_load_anchors`).
   - Why the last rule: the finalizer puts the `init_x();` call of such a module, or of the module after an anchor, at the top level of the program (see "Run at load" and "Declarations before the first call"). In a group module, that place is the body, which runs in the wrapper of the root. In `group_run_at_load_anchor`, the anchor `r.js` would get the member `m.js`, and the init call of `l.js` would run in the wrapper of `r.js`. Then `w.js` runs before `l.js`.
   - A module that its chunk runs at load has an eager importer, so the next step keeps the wrappers of the module and of its static imports. Thus the module gets no members, and its check is only a guard.
3. `modules_that_keep_wrapper`: entries, modules with a deferred namespace (`deferred_namespace_ref`), modules with a state record (the ready checks of their tracked importers call the wrapper, so such a module can be a root but not a member), `DeferredAccess::Esm` targets, the modules that eager code reaches through static records, all modules of an inline common chunk record, the modules that `ensure_lazy_module_initialization_order` moves an init call to or from (`remove_map`, `insert_map`), and each module whose wrapper a chunk exports.
   - Why the last rule: the cross-chunk links add the wrapper of the owner of each symbol that a chunk imports (`add_depended_symbol_with_wrapped_esm_init`), also when the importing chunk does not call it. Without the rule, a member loses its declaration, but its chunk still exports it, and Node does not load the chunk (`SyntaxError: Export 'init_x' is not defined in module`).
   - The rule reads the keys of `exports_to_other_chunks`, which are canonical refs. The table also has the entry exports.
   - The same set goes into `commonjs_modules_of_groups`, so an exported `require_x` stays at the top level.
   - A module that keeps its wrapper is a root. Thus the rule can split a group: the module keeps its own private members.
4. Callers. An import record of an included module, or a restored init call (`transitive_init_targets`), is a call. A call is plain if it is a non-defer `ImportKind::Import` record (or a restored call) from a module of the same chunk.
5. Candidate: a groupable module that does not keep its wrapper and has only plain callers. The other groupable modules are the first roots.
6. Fixed point (greatest):
   - A candidate that only one root reaches through candidates gets that root as its owner.
   - A member with a caller that is not its root or a member of the same root loses its owner. This repeats until no member changes.
   - The candidates with no owner are shared modules. The shared modules that a module outside the shared part calls become roots, and the loop starts again. Thus a shared module can have its own group. If each shared module has only shared callers (a cycle), all of them become roots.
   - A root with a no-op init (`init_is_noop`) gets no group.
7. CommonJS modules (`commonjs_modules_of_groups`): a CommonJS module of a deferred closure goes into the group of a root when each caller is in the same chunk and is one of these (least fixed point):
   - a plain `import` of a member or of the root. The finalizer puts the `require_x()` call of a static import in the body of the importer.
   - a `require()` of a CommonJS module that goes into the same group. The whole code of a CommonJS module is in its factory.

   A `require()` of an ESM module does not qualify, because it can be in a hoisted function at the top level. A root with no members can also get CommonJS modules. This is also true when the chunk has only one groupable module, or when no module is a candidate.

8. The result: `concatenated_wrapped_module_kind` is `Root` or `Inner`, and `chunk.module_groups` gets one `ModuleGroup` for each group. A root with no members gets no group, and keeps the kind `None`. A CommonJS module of a group keeps the kind `None` and its `require_*` wrapper.

`compute_wrapped_esm_init_metadata` runs before the groups exist, so `init_is_noop` reads each module as a module with no group. This is safe: a root with a no-op init gets no group (step 6), and no code calls the init of a member.

### Finalizer: `crates/rolldown/src/module_finalizers`

- `impl_visit_mut.rs`: a root or a member puts its declarations, then its body, at the top level of its program. It has no wrapper in the program. `RenderedConcatenatedModuleParts::body_start` is the index of the first statement of the body. The finalizer records it after the last change to the statements (the removal of the empty statements of the JSON inline).
- A root also records the text of its wrapper (`group_root_wrapper_text`). The finalizer prints the wrapper with an empty closure and splits the text at its only `{}`. Thus the text has the hoisted form, the canonical names and the PIFE setting of a wrapper that has no group.
- `mod.rs`: the finalizer records the steps of each body in `RenderedConcatenatedModuleParts::group_events`, in source order:
  - `Member(idx)`: an import of a member. The finalizer removes the init call.
  - `Call(text)`: the text of an init call of a module outside the group.
  - `Init(text)`: a statement that writes a binding or a namespace object at the place of an import or a re-export: `var import_x = __toESM(require_x())`, `var import_x, x_deferred = __deferNs(...)`, `__reExport(p_exports, __toESM(require_x()))` or `__reExport(p_exports, x_exports)`.
- `move_group_init_stmts` runs at the end of `remove_unused_top_level_stmt`. The statement of each `Init` step with a later `Member` step moves out of the body, and the step gets its text. A `var` declaration becomes an assignment, and its names go into the hoisted `var` list of the module. The other statements stay in the body, and their steps go away. The positions that the loop recorded before the move (the end of the imports, and the place of the `__name()` statement of `export default function () {}` with `keepNames`) become smaller by the number of moved statements before them.
- Why the move: a member body runs before the whole body of its importer. A wrapper runs the import statements in source order, so the binding of an import is ready before the init call of each later import. Without the move, a member body can read a binding before its statement runs. A cycle is not necessary: in `group_cjs_exports_snapshot`, a member adds a property to the exports of a CommonJS module, and the root must make its namespace before that.
- `finalize_modules` (`crates/rolldown/src/stages/generate_stage/finalize_modules.rs`) keeps the parts of each root and member in `Chunk::module_idx_to_render_concatenated_module`.
- Invariant: no code refers to the `wrapper_ref` of a member (a `debug_assert` in `finalized_expr_for_symbol_ref`), and no chunk exports it (`modules_that_keep_wrapper`).

### Rendering

- `finalize_modules` prints the body of each root and member as its own `Program` (`render_normal_module_group_body` in `render_ecma_module.rs`), before it prints the declarations. The body goes to `ModuleRenderOutput::group_body`.
- `ensure_lazy_module_initialization_order` moves some import statements to an earlier module of the chunk. `finalize_modules` adds them at the start of that program after all finalizers ran. The earlier module always has `WrapKind::None`, so it is not in a group (a `debug_assert` in `finalize_modules`). Thus no root or member gets these statements, and its `body_start` stays correct.
- `take_group_body_comments` gives each comment to the part where a print of the whole program puts it. A comment goes to the declarations if it is at position 0, if it is in the span of a declaration statement, or if it is a legal or a coverage comment before the last declaration statement (Oxc prints these as orphan comments before the next statement). All other comments go to the body.
- `render_grouped_ecma_module` (`crates/rolldown/src/utils/render_ecma_module.rs`) joins the two outputs, each with its own sourcemap. `RenderedModuleSource::group_split` is the number of sources of the declarations.
- `render_deferred_groups` (`crates/rolldown/src/ecmascript/format/esm.rs`) appends the declarations of each module in chunk order. For a root, it then appends the start of the wrapper text and the whole wrapper declaration (`var require_x = __commonJSMin(...)`) of each CommonJS module of the group. Then `append_group_member_bodies` appends the member bodies, and the root appends its pending steps, its own body and the end of the wrapper text. The member bodies and the pre-calls can thus call each moved `require_x`. The engine compiles a moved factory with the root wrapper, not at startup.
- `append_group_member_bodies` walks the steps depth first, like the spec `InnerModuleEvaluation`. A member body comes after the bodies of the members that it imports. The `Call` and `Init` steps of a module are pending, in their order, until the walk adds the next member body. Then the walk writes them before that member body:
  - A `Call` step becomes a pre-call: a copy of the call, so that the module outside the group still evaluates first. A pre-call that an earlier pre-call of the same group made is not added again.
  - An `Init` step is written one time, because it is pending only one time.
- A `Member` step of a member that already ran adds nothing, and the pending steps stay pending. At the end of the steps of a module, the walk writes the pending steps up to the last `Init` step, before the body of the module. The body makes the calls after it (`group_init_visited_member`).
- The debug comment (`// path`) of a member body comes before that body in the root wrapper. The root gets a second comment only if a CommonJS wrapper or a member body comes before its own code. A root with no declarations gets its comment before the start of its wrapper.

### Limits

- The sourcemap lists the source of a root or a member two times in `sources`, because `ConcatSourceMapBuilder` does not merge equal sources. The mappings are correct.
- The texts of the `Call` and `Init` steps have no mappings in the sourcemap.
- Without minify, the member bodies, the moved CommonJS wrappers, the code of the root and the end of the root wrapper have no indent in the root wrapper. The default `dce-only` minify prints the chunk again with the correct indent.

### Tests

The fixtures in `crates/rolldown/tests/rolldown/topics/import_defer/` with the prefix `group_`:

- `group_conditional_require`: a module that only a `require()` evaluates keeps its wrapper.
- `group_pre_call`: the pre-call of a shared module before a member body.
- `group_member_throws`: two accesses throw the same error, and the member body runs one time.
- `group_cycle`: a cycle in a group, and a cycle through shared modules with a group of a shared module.
- `group_nested_defer`: a deferred import in the closure stays lazy.
- `group_state_record`: modules with a state record keep their wrappers, with a pre-call.
- `group_commonjs`: CommonJS modules of a group (also a `require()` chain) move into the root wrapper. A CommonJS module that eager code imports, or that a hoisted function requires, stays at the top level.
- `group_cjs_one_root`, `group_cjs_two_roots`: roots that import only CommonJS modules get their CommonJS wrappers, with one groupable module and with no candidates.
- `group_cjs_exports_snapshot`: with no cycle, the namespace of a CommonJS module is made before a member body changes its exports.
- `group_cjs_cycle`, `group_deferred_cjs_cycle`, `group_star_cycle` cover an early read of a CommonJS binding, a deferred CommonJS namespace or a key of an `export *` inside a group.
- `group_cjs_import_stays`: an `Init` step with no later member stays in the body, after the init call before it.
- `group_init_visited_member`: each later member already ran, so the moved statement comes before the body of its module.
- `group_keep_names`: `keepNames` with a moved statement before `export default function () {}`.
- `group_marker_text`: user code that has the text of the old group marker does not change.
- `group_pife`: the root wrapper text with the default PIFE setting and with `pifeForModuleWrappers: false`.
- `group_sourcemap`: the mappings of the declarations and of the body of a root and a member.
- `group_comments`: each legal comment prints one time, in the part where a print of the whole module puts it.
- `group_exported_wrapper`: a chunk exports the wrapper of a module that the other chunk does not call. The module keeps its wrapper. The config sets `format`, so that the extended variant runs with `minifyInternalExports: false`. That branch of `deconflict_exported_names` stores the keys without `canonical_ref_for`.
- `group_run_at_load_anchor`: the anchor of a module that its chunk runs at load is not in a group.

The Node tests cover non-recursive groups with and without outgoing dependencies, and the fallback for a return edge or a callback (see "Whole-build fallback").

## Known gaps

- The warnings of a fallback come again on each incremental rebuild.
- With the option on, the devtools event `ChunkGraphReady` comes after the export modes and the init plan, so that it lists the init chunks. Thus a build whose export modes fail sends no such event. With the option off, the event keeps its place.
- In `cjs` output with `strictExecutionOrder`, the runtime module goes into its own chunk. The link stage wraps the closure modules, and the order lowering then moves the runtime out of the entry chunk. It moves the runtime back only for `esm` output (`fold_runtime_chunk_after_order_lowering`). A build with the option off has the same layout when the link stage wraps a module, for example a CommonJS module.
- In a closure module, a top-level `arguments` is the arguments object of `init_x`, and direct `eval` code runs in `init_x`. The RFC (discussion #11887) lists this limitation for users.
- The deferred namespace object of a CommonJS module, or of a module with dynamic exports, gets its keys at the first evaluation. Before that, `Object.isExtensible(ns)` gives `true`, and after `Object.preventExtensions(ns)`, the first evaluation throws a `TypeError` when the namespace has keys (see `__deferNs`).
- The test262 test `promise-prototype-then-not-called` fails: the output loads the chunk of the target with a native `import()`, and the `import()` of Node.js calls `Promise.prototype.then`.

## Related

- [design.md](./design.md) — why one fallback for the whole build, why a chunk initializes a lazy host after its import, the decisions for `import.defer()`, for external modules, for the deferred groups and for the PIFE hint
- `../runtime-helpers/implementation.md` — the runtime helpers of `import defer`
