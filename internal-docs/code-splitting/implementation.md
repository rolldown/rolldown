# Code Splitting

The rationale and target architecture are documented in [design.md](./design.md). This file describes the current implementation, where generate-stage order lowering owns wrappers and importer overlays in `OrderWrapState` without changing link-stage `WrapKind` or user statement inclusion, and final interop/order init facts are sealed separately in `FinalEsmInitMetadata`. One strict-mode exception stays at the link stage: `wrap_modules` forces `WrapKind::Cjs` onto every CommonJS module when `strictExecutionOrder` is enabled and `codeSplitting` groups are configured, because order lowering only wraps ESM modules while the interop rules leave a CommonJS module nobody imports (a CommonJS entry in cjs output) eager — a co-locating group would otherwise run one entry's top level while loading another. The wrap is gated on groups being present because only a group can move such a module out of its own entry chunk; without groups the raw body is safe where it is and preserves the entry's Node module contract (`module.filename`, `require.main === module`, the `exports` object shape), which a wrapper's synthetic `module`/`exports` parameters cannot reproduce.

## Summary

Code splitting determines which modules go into which output chunks. Rolldown uses a BitSet-based reachability model — the same fundamental approach as esbuild and Rollup. Each entry point gets a bit position, modules are marked with the set of entries that can reach them, and modules with identical reachability patterns are grouped into the same chunk.

## Why BitSet-Based Reachability?

All three approaches to code splitting in the ecosystem solve the same problem: given N entry points and M modules, assign each module to exactly one chunk such that no module is duplicated and every entry loads exactly the modules it needs.

**Webpack's approach (constraint-based heuristics):** Uses `SplitChunksPlugin` with configurable rules — `minSize`, `minChunks`, `maxAsyncRequests`, cache group priorities. This gives users maximum control but accepts code duplication as a trade-off for fewer HTTP requests. The rules-based system can't guarantee zero duplication.

**Rollup's approach (entry set coloring):** Builds a `Set<entryIndex>` per module, groups modules with identical sets. Uses `BigInt` bitmasks for efficient set operations. Guarantees zero duplication. Supports `experimentalMinChunkSize` for merging small chunks.

**esbuild's approach (BitSet reachability):** Assigns each entry a bit position, propagates through the graph, groups by identical `BitSet`. Conceptually identical to Rollup's coloring but implemented with compact bitwise operations at file level. Guarantees zero duplication. Minimal user configuration.

Rolldown follows the esbuild/Rollup model because:

1. **Zero duplication guarantee** — Every module appears in exactly one chunk. No user configuration needed to avoid duplication pitfalls.
2. **Deterministic output** — Same input always produces same chunks. No heuristic thresholds to tune.
3. **Performance** — BitSet operations (union, intersection, equality) are O(entries/64) per operation, making the algorithm O(modules × entries) overall. This is critical for large codebases.
4. **Rollup compatibility** — As a Rollup successor, matching Rollup's splitting semantics minimizes migration friction.

The trade-off is that this approach can produce many small chunks when there are many entry points with different reachability patterns. The chunk optimizer (see below) mitigates this by merging small common chunks back into entry chunks when safe.

## How Other Bundlers Handle Key Problems

| Problem                    | Rollup                                                  | esbuild                                                 | Rolldown                                                                         |
| -------------------------- | ------------------------------------------------------- | ------------------------------------------------------- | -------------------------------------------------------------------------------- |
| Shared module detection    | `Set<entryIndex>` per module                            | `BitSet` per file                                       | `BitSet` per module                                                              |
| Separate chunk vs. inline? | Always separate; `experimentalMinChunkSize` for merging | Always separate; no merging                             | Separate by default; optimizer merges into entry chunks                          |
| Circular chunk deps        | Warns; allows cyclic reexports                          | Enforces acyclic static chunk graph                     | Enforces acyclic via `would_create_circular_dependency` check before every merge |
| Dynamic imports            | New entry points; computes "already loaded" atoms       | New entry points; rewrites to chunk unique keys         | New entry points; facade elimination for empty dynamic entries                   |
| External modules           | Excluded from chunk graph                               | Excluded from bundling                                  | Filtered from entry list at source (never get bit positions)                     |
| Granularity                | Module level                                            | File level (was statement-level, backed off due to TLA) | Module level                                                                     |

## Pipeline

The entry point is `generate_chunks()` in `code_splitting.rs`, called from `GenerateStage::generate()`.

```
generate_chunks()
    │
    ├─ pre_chunk_order_state()        Discover possible order wrappers and consumer-local routes
    │
    ├─ init_entry_point()             Assign bit positions, create entry chunks
    │
    ├─ split_chunks()
    │    │
    │    ├─ pre_chunk_init_dependencies()             Retained initializer loading edges
    │    ├─ determine_reachable_modules_for_entry()   BFS + importer-local route bits per entry
    │    │
    │    ├─ apply_manual_code_splitting()             User-defined chunk groups (manualChunks)
    │    │
    │    ├─ Module assignment         Group modules by identical BitSet → chunks
    │    │
    │    ├─ ChunkOptimizer           Merge common chunks into entry chunks, extract leaking dynamic
    │    │                           entry namespaces, remove empty facades
    │    └─ try_merge_runtime_chunk() Optionally merge the standalone runtime into a safe host
    │
    └─ Chunk exec-order assignment    → ChunkGraph    Provisional module-to-chunk assignment

Post-ChunkGraph processing (in generate()):

ChunkGraph
    │
    ├─ finalize_chunk_plan()
    │    ├─ finalize provisional namespace/external facts
    │    ├─ analyze_execution_order()                Build an OrderWrapPlan with per-module reasons
    │    ├─ if runtime_evicted_for_analysis
    │    │    ├─ ensure_runtime_module_for_order_wraps()
    │    │    ├─ find_entry_level_external_module()
    │    │    ├─ finalized_module_namespace_ref_usage()
    │    │    └─ analyze_execution_order()
    │    ├─ plan_grouped_dynamic_imports()            Plan eligible awaited imports in manual groups with `strictExecutionOrder` off.
    │    ├─ apply_order_wraps()                      Lower the plan into wrappers and topology edits
    │    │    └─ ensure_runtime_module_for_order_wraps()   Re-place the runtime, then sole-consumer fold
    │    ├─ recompute metadata if topology changed
    │    ├─ sweep_unused_runtime_module()            Drop a runtime with no source or order-state demand
    │    ├─ compute_wrapped_esm_init_metadata()       Derive sealed init facts for the current layout
    │    ├─ compute_cross_chunk_link_state()          Derive imports/exports, including synthetic symbols
    │    ├─ preserve_strict_entry_signatures()        Separate public facades from internal exports
    │    ├─ rederive init facts and links if facades changed topology
    │    └─ validate final output shape
    │
    ├─ used_symbol_refs.seal()                        Freeze liveness; the sweep is the last writer
    │
    ├─ select_inline_common_chunks()                 inlineChunks: pick records on the derived edges, register registry demand, derive again
    ├─ commit_cross_chunk_links()                     Write the derived links into the chunk graph
    │
    ├─ apply_inline_common_chunks_links()             inlineChunks: project record edges onto files
    │
    ├─ ensure_lazy_module_initialization_order()      Reorder wrapped module init calls
    │
    └─ merge_cjs_namespace()                          Merge CJS namespace objects
```

`merge_cjs_namespace()` follows the same rule as the deferred merge: the canonical symbol of each `exports_to_other_chunks` key stays a key. See [Shared CommonJS namespaces](../import-defer/implementation.md#shared-commonjs-namespaces).

**Key files:**

- `crates/rolldown/src/stages/generate_stage/code_splitting.rs` — pipeline orchestration, `generate_chunks()`, `ensure_lazy_module_initialization_order()`
- `crates/rolldown/src/stages/generate_stage/order_analysis.rs` — `strictExecutionOrder` analysis and the reasoned `OrderWrapPlan`
- `crates/rolldown/src/stages/generate_stage/order_wrapping.rs` — applies order wrappers after chunk assignment
- `crates/rolldown/src/stages/generate_stage/order_wrap_state.rs` — owns synthetic wrapper/carrier declarations, importer overlays, namespace/runtime requirements, and re-export routing evidence
- `crates/rolldown/src/ast_scanner/independent_init.rs` — proves local initialization independent of outside state for ESM-only consumer-local routes
- `crates/rolldown/src/stages/generate_stage/compute_wrapped_esm_init_metadata.rs` — derives the sealed final no-op and excluded-statement init facts shared by interop and order wrappers
- `crates/rolldown/src/stages/generate_stage/finalize_chunk_plan.rs` — final topology boundary before output metadata and validation
- `crates/rolldown/src/stages/generate_stage/entry_facades.rs` — strict entry-signature checks and the facade conversion shared with order lowering
- `crates/rolldown/src/stages/generate_stage/dynamic_already_loaded.rs` — Rollup-style dynamic import already-loaded atom reduction
- `crates/rolldown/src/stages/generate_stage/chunk_optimizer.rs` — merge/optimization
- `crates/rolldown/src/stages/generate_stage/runtime_module_sweep.rs` — post-optimization runtime-demand sweep
- `crates/rolldown/src/stages/generate_stage/inline_common_chunks/` — `inlineChunks`: selection, placement, physical projection, per-carrier finalization of records (see `internal-docs/inline-common-chunks/`)
- `crates/rolldown/src/chunk_graph.rs` — output data structure
- `crates/rolldown_utils/src/bitset.rs` — compact reachability representation
- `crates/rolldown/src/types/linking_metadata.rs` — immutable link-stage `wrap_kind()`

Wrap-all (the default strict mode) seeds the plan from the expected orders alone and skips prediction; `experimental.onDemandWrapping` enables the selective analysis. Namespace usage and entry-level external re-exports are first finalized on the provisional graph. They are recomputed when order wrapping or strict entry facades change topology.

`plan_grouped_dynamic_imports` can remove an empty dynamic facade that imports back into a manual group. At least one waiter is in the target's chunk. The facade imports that chunk while the waiter's `await` holds it, so it never settles, whatever the module order. The target's initializer runs only when a waiter reaches its `await import(...)`, so the target's position in the chunk does not matter. Each live site uses a one-argument `await import(...)` as a whole top-level expression, an initializer in an unexported variable declaration, or the value of a simple identifier assignment. [Statement inclusion](../ast-mutation/implementation.md#statement-inclusion) maps the live site to its declarator even when siblings have been removed from the graph. The target must be synchronous, with no static importers or retained static dependencies other than the runtime. The first call to the shared initializer creates the namespace object that every qualifying import receives.

`create_order_wrap_entry_facades` and `restore_order_wrap_entry_facades` share one statement-aware scan of live dynamic importers. When a pure dynamic entry has a synchronous activation target and every surviving call site can be rewritten, the create path avoids minting a strict-only facade (or the restore path leaves an optimizer-removed facade dead): the implementation chunk is marked common, `common_chunk_exported_facade_chunk_namespace` requests namespace extraction, and `rewrite_dynamic_import_for_merged_entry` carries the trigger at each call site. An ordinary entry carries its single ESM init target; a consumer-local entry carries its complete cached namespace target list, so the intentionally empty shared barrel wrapper is never used as activation. Same-chunk rewrites call the list directly. Cross-chunk rewrites make the host chunk depend on and export every leaf/carrier wrapper alongside the simulated namespace, then invoke those exported wrappers in list order before returning the namespace. TLA-tainted entries or targets, callable-`then` host namespaces, emitted/user entries, and entries with any entry-level external star retain a real facade. Converting an external-star entry to a common chunk removes the facade's format-specific merge. ESM loses its chunk-level `export *`; CJS-like formats replace a deduplicated `Object.keys` merge with per-record `__reExport` calls, which also differ for primitive module values, and a transitive star is not available from the entry module's direct records at all. The chunk's `entry_level_external_module_idx` covers direct and transitive chains, so one format-independent guard preserves all of these interfaces. This external-star guard is create-path-only; the restore path relies on the chunk optimizer's simulated-namespace handling, whose external-star preservation is handled separately. If the restore path has already revived an empty facade because its own collapse proof failed, the create path cannot reclassify that facade as an implementation chunk.

When manual-group planning or strict facade planning moves a dynamic entry's trigger to its import sites, it records a synthetic namespace declaration and its runtime demand in `OrderWrapState`. Order lowering computes the runtime-symbol closure before final cross-chunk linking. The state stores the exact export names selected by `DynamicImportExportsUsage` and the non-inlined bindings behind them. The names preserve the facade's export keys even when another alias of the same canonical binding is live elsewhere. Binding references let normal cross-chunk linking import every target of a getter after the entry becomes a common chunk. A semantic namespace consumer keeps the complete interface. Runtime demand includes `ExportAll`, and entries that need an external-star merge retain their facade.

`finalize_chunk_plan` sweeps unused runtime helpers after order lowering and namespace/external finalization, then derives sealed init facts and cross-chunk links. Strict entry signatures compare the actual exported symbols, including generated wrappers, namespace objects, and import bindings, against the entry's canonical public exports. A strict entry needing an internal export becomes a common implementation chunk behind a public facade. An unwrapped CommonJS entry module moves into the public facade because its `exports` and `module.exports` writes address that file; its dependencies remain in the original chunk, which becomes common. `create_entry_facade` preserves entry naming, reference-ID routing and creation metadata for both signature preservation and order lowering. A signature facade preserves the entry module set and module-level runtime demand, so the sweep can precede it. After a split, namespace/external facts and chunk order are refreshed and the derived init facts and links are replaced. An unchanged layout reuses the first derivation through the final commit.

An `exports-only` entry with dynamic star exports requires a strict signature even when it has no statically known export names.

With `preserveModules` and ESM output, each CommonJS file normally ends with `export default require_x()`. In a cycle that call can reach a wrapper whose file has not run yet (#11348). Hoisting the wrappers alone would start the cycle at the last dependency and change which module sees partial exports.

`generate_chunks` uses the same synchronous components as export-mode selection. When a cycle spans multiple source files and every included member has a CommonJS wrapper or a live synchronous ESM interop initializer, `create_entry_facade` keeps each public export at its original path and puts each wrapper in a separate common chunk. Deferred and async ESM initializers have their own evaluation rules. Wrapping for strict execution order happens later. A self-require already has its wrapper when the body runs, and CJS output already uses a lazy getter for the named export mode.

The wrappers import one another without running the module bodies. The first facade to load, or the first `require()` call, starts evaluation. A direct CommonJS default binding from the linker belongs to the facade. Keeping both `require_x()` and `init_y()` outside the cycle matters when `x.cjs` can require `y.mjs` and `y.mjs` statically imports `x.cjs`. An entry that reaches the cycle through `x` could otherwise run `init_y()` before the assignment to `require_x`, even if the require inside `x` is lazy (fixture `misc/preserve_modules/mixed_require_cycle`).

Node resolves `__dirname` and runtime `require()` calls relative to the file containing the wrapper. The wrapper takes the facade's sanitized name with a `.require` (CommonJS) or `.init` (ESM) suffix so that a template like `[name].js` puts both files in the same directory. Public files claim their names first, so a real `lib/a.require.cjs` keeps `lib/a.require.js` when `lib/a.cjs` needs a wrapper.

An ESM command line entry may check `import.meta.main` or compare `import.meta.url` with its invocation path. When a retained statement uses `import.meta`, the public facade passes its metadata to an accessor on the shared initializer before calling it. A static initializer call, a lazy `require()` or a binding from a package with `sideEffects: false` can bypass the facade entirely. Importing the facade back from the wrapper would run the module too early.

On the first read through a wrapper, `render_preserved_import_meta` supplies a copy of the wrapper's metadata with the public output URL and Node paths. The Node CommonJS shim uses the same accessor for `__filename`. The accessor caches the first object, so loading the public file later preserves object identity and any user changes. Its filename calculation uses JavaScript string lengths and the host's path separator. The usual sibling layout only changes the basename.

A wrapped CommonJS input entry in CJS output with `exports: "auto"` or `"default"` keeps a strict signature regardless of `preserveEntrySignatures`. Its entry chunk returns the module's `module.exports` value, so additional cross-chunk exports must stay in a separate chunk. Explicit `exports: "named"` keeps the named-export interface.

Missing-export shims are part of the module's public interface. `bind_imports_and_exports` registers named-import shims, discovers missing static namespace members, and propagates the synthesized names through star re-exports before collecting canonical exports. Entry-signature checks, namespace generation, and export naming all use that interface. Creation emits one `SHIMMED_EXPORT` warning per module/name when `shimMissingExports` is enabled; implicit empty-module shims remain silent. Public entries and observed namespaces retain their shim names even when the requesting import binding is unused.

Star propagation runs after declared exports have been resolved. Shims cannot replace real exports or resolve genuine ambiguities. A module's own shim shadows star fallbacks; among fallback paths, the first path in source order supplies the `undefined` binding. The traversal excludes default exports, honors explicit exports, handles cycles, and records the selected path for strict execution order.

`compute_wrapped_esm_init_metadata` produces a sparse `Sealed<FinalEsmInitMetadata>`: absence of a module entry means the default no-op/empty-target values, not absence of a wrapper. `Sealed<T>` has a private field and constructor, exposes only `Deref`, and offers neither `DerefMut` nor an unwrap operation. Final cross-chunk linking and module finalization consume the same result for the completed topology. The earlier `predicted_static_import_edges` pass explicitly marks final metadata unavailable instead of manufacturing an empty sealed artifact; its Project-mode obligation traversal remains separate and conservative.

Both modes consume the same frozen tree-shaking facts. `order_wrapper_is_reexport_transparent` identifies pure ESM order wrappers that are only init-routing waypoints. `consumer_local_reexport_plan` extends that category to barrels whose retained statements are direct re-exports and whose generated CJS interop can be extracted safely, and to interop ESM barrels with independently initialized static dependencies. Tree-shaken local declarations contribute no executable body. For CJS records it creates one `OrderCjsCarrierKey { importer, record }` per retained record and maps each affected export/facade symbol to that carrier. The CJS importee's finalizer declares the memoized carrier and namespace in the importee's chunk.

`has_independent_initialization` records the local AST proof in `EcmaViewMeta::IndependentInitialization` for strict builds with tree shaking enabled. It tracks initialized local symbols in source order, preloads hoisted function declarations, and accepts only inert allocations and expressions that cannot observe outside state or throw. `independently_initialized_esm_modules` closes this proof over resolved static imports with a reverse-index rejection worklist. It rejects CJS, externals, synchronous SCCs, TLA, generated missing-export assignments and explicit effectful/no-treeshake contracts. `Analyzed(true)` alone is insufficient to reject a candidate because wrapped star-re-export glue sets that bit. ESM-only route seeds require enabled code splitting and immutable link-stage `WrapKind::Esm`; ordinary unwrapped ESM-only forwarders require both an accepted inner route and the complete dependency proof. The fixpoint tracks CJS carrier routes separately, retaining their record-based eligibility across pre-chunk placement and lowering. The existing module initializers still own the leaf data assignments and once-only guards.

Pre-chunk placement preserves empty forwarding waypoints, but does not propagate an inner route with `ModuleNamespaceIncludedReason::Unknown` as an unconditional dependency. Consumers that expose the namespace already have symbol-derived `load_dependencies` for its owner, and the shared resolver supplies every retained member initializer. A retained namespace also keeps the owners of any nested namespace objects referenced by its getters reachable.

`consumer_local_reexport_records` selects direct ESM re-export records in mixed modules from immutable scan/link facts. A module accepted as a consumer-local route is not mixed. It retains no local statement and owns no init calls, so nothing would initialize its non-routed exports. For the same reason, a consumer never delegates its targets to an unwrapped route in its own chunk. A single reverse-graph walk propagates side effects, `EcmaViewMeta::ExecutionOrderSensitive`, and unsupported initialization shapes through static imports and retained binding dependencies. Eligible records are stored in `OrderWrapState::consumer_local_reexport_records`; a wrapped module keeps its local wrapper. Ordinary body dependencies and namespace-valued exports stay on the module's initialization path.

The per-record collector returns selected forwarded targets before the mixed module's own initializer. Non-routed exports are delegated to that initializer only when it is reachable; an unwrapped mixed module leaves the obligations of its consumed bindings with the consumer, and the on-demand plan wraps an included mixed module whose wrapper would own a non-routed hop to a planned module. Each such mixed module initializes those planned targets from its own wrapper (see [design.md](./design.md#tree-shaking-parity-across-strict-modes)). `record_owns_reexport_init` keeps frozen forwarding paths consumer-owned at routed records, and the excluded-hop traversal visits their selected dependencies before adding the local wrapper. The same records are omitted from included obligations, excluded-statement metadata, and wrapper-import overlays. Pre-chunk reachability consumes the selected targets while preserving the mixed module's ordinary dependency union. Cached namespace activation lists follow the same ownership rule for entry prologues and collapsed dynamic imports.

For statically resolved namespace-member reads, linking records the named import's forwarding prefix and each resolved member's re-export hops as one retained path (`MemberReadStarReexportPath`), together with the reading statement and the final binding. A namespace import that is re-exported contributes its import record before the path continues through the selected member. `collect_frozen_reexport_usage` retains the path only while that statement is included and the binding is used, so a direct import of the leaf elsewhere keeps no forwarding hop alive on its own (`export_star_reexported_namespace_dead_reader`). This lets an outer wrapper initialize the leaf even when tree shaking removes the intermediate namespace and its barrel (`issues/11033`).

`collect_wrapped_esm_init_targets_for_import_record` then resolves obligations per consumer into `WrappedEsmInitTarget::{Module, CjsCarrier}`: it filters named specifiers by local facade liveness, follows consumed re-export facades recorded in `OrderWrapState`, resolves static namespace-member reads from included `StmtInfo` references, expands all exports only for opaque namespace use, and applies the same constant-inline bypass as the inclusion pass. It also recursively includes effectful carriers and sorts them with selected leaves by the full nested record path. `sort_consumer_local_targets` visits each forwarding module once in source order and assigns record ranks before descending. Child routes resolve before symbol-owner fallbacks, while a fallback retains the parent's earlier rank. This preserves nested path ordering without scanning every import and named binding again for each comparison in a large barrel. Emit, cross-chunk Register, on-demand Project, and pre-chunk placement consume this same target model. An unwrapped consumer still registers the leaf initializers that its included imports of consumer-local routes emit. This lets wrap-all emit more wrappers without retaining or executing more user code than on-demand.

Lowering also caches the complete namespace targets for every consumer-local route. Entry prologues and collapsed dynamic-entry call-site triggers use that list when the route itself is an entry. Included import/re-export records and namespace-retained excluded `export *` records use `collect_wrapped_esm_init_targets_for_import_record`, including routes whose link-stage interop kind is `WrapKind::Esm`. The star-record branch selects names owned by that record in `star_export_record_by_name` and present in the importer's non-ambiguous export surface. This excludes `default`, shadowed names, and conflicts even when another consumer keeps their defining wrappers live. Mixed-module local initializers remain separate from consumer-owned forwarded targets. Calls stay inside the consuming wrapper's memoized guard and at the re-export record position. Final metadata filters resolved targets against final live chunk placement before Emit and Register consume them.

A re-export-transparent wrapper owns no init calls. For emission and registration, `record_is_init_obligation` returns false for every record of a transparent importer. Consumer-local routes suppress all their static import records, including source imports normalized into direct re-exports while retaining plain-import record metadata. The finalizer removes their forwarding glue, cross-chunk linking skips those statement references and the empty shared wrapper reference, and `transitive_esm_init_targets` returns no targets for either an order-wrapped transparent module or an interop-wrapped consumer-local route. Other interop modules retain legacy excluded-statement metadata. The per-record resolver (`collect_wrapped_esm_init_targets_for_import_record`) routes each consumer's named or star import through the wrapper to the leaves that consumer reads. If the wrapper kept those calls, its chunk would import a leaf placed beside one of its consumers, creating a static chunk cycle even when the source graph is acyclic.

The resolver also routes through a transparent wrapper that has dynamic exports. A consumer that reads a name only the runtime `export *` provides needs the wrapper's namespace object, and building that object gives the wrapper execution dependencies, so such a wrapper is not transparent and its consumers call its `init_*`.

Projection (`ObligationPurpose::Project`, read by chunk placement and emergent-cycle prediction) keeps the records of a transparent wrapper that is not a consumer-local route. Chunk placement resolves a route from the record that imports it, and for a route behind the wrapper that record is the wrapper's own; dropping it would leave the CommonJS module behind the route assigned to no entry.

The CJS-carrier portion of `consumer_local_reexport_plan` uses a monotone fixpoint so a carrier-free outer barrel can become a routing waypoint after its inner carrier-owning barrel is accepted. It rejects tree-shaking-disabled builds, synchronous `import`/`require` SCC members, modules targeted by an opaque CommonJS `require()`, modules whose own `init_*` wrapper is required by deferred evaluation (retained deferred member accesses, retained deferred namespace objects, dynamic `import.defer()` or live dynamic imports into a deferred closure, and live deferred readiness/evaluation-state dependencies), TLA-tainted modules, dynamic exports, CJS `export *`, shimmed exports, and any retained statement that is not a direct re-export. These cases retain the existing monolithic init path, while ordinary forwarding barrels inside a deferred closure without direct deferred initializer demand retain consumer-local routing. A direct require target or deferred target stays monolithic; if its excluded import or re-export record has live local binding demand, an observed namespace, or a recorded consumed re-export path reaching a downstream consumer-local route, final metadata resolves only those retained consumer-local targets inside the monolithic guard without eagerly initializing unused lazy carriers. The SCC fallback keeps one module-level evaluating guard around mixed ESM/CJS cycles. A carrier is eager only when both its source record is side-effectful and the barrel's own side-effect contract retains that record unconditionally, so `moduleSideEffects: false` on the barrel can keep an otherwise effectful CJS route lazy. Recursive eager-carrier discovery applies this side-effect gate at every forwarding hop, so an outer `moduleSideEffects: false` barrel also blocks a deeper carrier from leaking into unrelated consumers. Carrier-owning barrels are forced into the on-demand plan even when provisional source order alone would not select them; otherwise their ordinary CJS lowering would reappear after placement.

Consumer-local eligibility never reads the order-wrap plan, and `apply_order_wraps` materializes a non-empty consumer-local plan even when that plan is empty (an all-interop graph, or an on-demand round with no at-risk modules): pre-chunk placement applied the same routes unconditionally, so skipping the lowering would emit the barrel's monolithic interop body against per-consumer leaf placement and cycle the chunks (#10515). The one exception is a single-entry build with code splitting disabled and an empty plan — there the probe's routes had no placement consumer, and an inert on-demand plan keeps its promise of flag-off-equivalent output (`cjs_reexport_barrel_code_splitting_disabled`). The disabled option alone is not the fact that matters: a plugin-emitted chunk still adds a second entry with per-entry placement (`disabled_splitting_emitted_entry` in the strict invariants suite), so the exception is keyed on entry count as well.

Excluded re-exports with a recorded retained path use the same boundary rule. `collect_order_wrap_esm_init_targets` computes which retained-path modules are reachable through an entirely side-effect-retaining chain before adding any off-path eager carrier; an explicitly selected carrier is still retained because that is binding demand, not eagerness. Computing the permission as an any-path reachability fact also makes converging retained paths independent of DFS order. A non-empty retained-path overlay drops its direct wrapper reference after recording the path: sealed init metadata registers exactly the resolver's targets, and finalization emits exactly those targets, so the otherwise-unused direct wrapper cannot create a bare cross-chunk import into a carrier-hosting chunk.

Order planning closes over sensitive suffixes, dependent importers/readers, and eligible sensitive modules in any static chunk SCC already touched by the plan. Under `onDemandWrapping` it then runs the emergent-cycle fixpoint in `order_analysis.rs` (`post_lowering_import_edges`): each round projects the plan's post-lowering `init_*` forwarding edges onto the pre-lowering baseline from `predicted_static_import_edges`, wraps every eligible module in a chunk cycle those edges close, and repeats until the at-risk set stops growing (see the design doc for the projected/omitted edge-source inventory). The same fixpoint wraps every eager module whose wrapper would forward `init_*` to a planned module through a tree-shaken re-export hop or a retained re-export path. `wrap_all_forwarded_importers` resolves each eager-eligible module's excluded-statement obligations with `compute_wrapped_esm_init_metadata`, reusing the wrap-all state built for CJS carrier discovery. Each round walks the reverse obligations from planned modules to close forwarding chains before rebuilding the plan. Set `ROLLDOWN_ORDER_DEBUG=1` for a stderr trace of the per-round SCC counts, forwarder additions, and final wrap delta.

The scanner derives a module's intrinsic order sensitivity without changing its tree-shaking result. The scanner uses `StmtEvalAnalyzer` for tree shaking and also guards [early lexical reads](../inline-const/design.md#reads-before-the-declaration-runs) in multi-declarator statements. For strict on-demand builds only, a statement in a module not already known to be sensitive gets a separate eager-evaluation reason walk when ordinary analysis has not classified that statement as order-sensitive. That walk follows top-level expressions, binding defaults and computed keys, immediately invoked function literals (including conditional/logical/assignment callees, directly invoked literal template tags, and the construction-time positions of a directly `new`ed class literal), and calls/new/tagged templates covered by `manualPureFunctions`; it stops at ordinary function and method bodies and at unconstructed instance initializers. Like `TopLevelReads`, it also honors `propertyReadSideEffects: false` as that option's documented contract: a getter or `Proxy` trap invoked through a certified property read stays invisible to order analysis. This separation prevents Oxc's valid tree-shaking early exits for pure calls or property operations from hiding an observable global read from order wrapping, while default builds, wrap-all builds, and cross-module tree-shaking re-analysis keep their existing hot paths and flags.

## Bit Positions and Entry Points

`init_entry_point()` iterates `link_output.entries` (an `FxIndexMap<ModuleIdx, Vec<EntryPoint>>`), assigning each entry a sequential bit position via `.enumerate()`:

```
entry_index 0  →  entry-a.js      →  bit 0  →  ChunkIdx(0)
entry_index 1  →  entry-b.js      →  bit 1  →  ChunkIdx(1)
entry_index 2  →  plugin.js       →  bit 2  →  ChunkIdx(2)
```

Dynamic imports are treated as entry points — they get bit positions and entry chunks just like static entries. This matches Rollup and esbuild behavior: a dynamic `import()` creates a new loading boundary, so the imported module needs its own chunk (or must be merged into an existing one).

The module loader excludes external modules from the entry list, so they never appear in `link_output.entries`. The filter is in `module_loader.rs`, where the loader collects dynamic imports as entry points. The loader does not add an external module to `dynamic_import_entry_ids`.

The filter reads `is_external` from the import record. That value is the same as the kind of the module. The loader makes sure of this. If one resolution of a module id is external and another resolution is not external, the loader stops the build (`check_external_conflict` in `try_spawn_new_task`, #11417).

User-defined entries and emitted entries are also safe:

- `load_entry_module()` rejects an external resolution with `entry_cannot_be_external`.
- The same conflict check rejects an entry whose id an import already made external.

External modules also never enter the entry list in esbuild. The filter also makes sure that **each bit position is equal to a chunk index**: `ChunkIdx::from_raw(bit_position)` is always valid.

See #8595 for the bug that motivated this filtering.

### Dynamic Already-Loaded Analysis

Before chunk materialization, Rolldown can reduce dynamic-entry bits for modules that are guaranteed to be loaded by every importer of that dynamic entry. This pass is controlled separately from common-chunk merging via `experimental.chunkOptimization: { mergeCommonChunks, avoidRedundantChunkLoads }`. The boolean form remains a compatibility alias for enabling or disabling both optimizers, while the object form allows each pass to be controlled independently. For example, when `main` statically imports `shared`, dynamically imports `route`, and `route` also imports `shared`, the `route` bit is removed from `shared` before modules are grouped into chunks.

The pass groups modules into temporary atoms by their current dependent-entry bitset, computes the static atoms loaded by each entry, then runs a fixed-point propagation over dynamic imports. A dynamic entry's already-loaded atoms are the intersection of the static and already-loaded atoms of all entries that can reach its included dynamic importers. Any atom already loaded for a dynamic entry can drop that dynamic entry bit, and modules are then regrouped by the reduced bitsets during normal chunk creation.

Both entry reachability and the acyclicity check are computed from predictions of the static imports emission will produce, but on two different graphs whose safe approximations point in opposite directions. The reachability graph must never claim an edge the emitted chunks lack (or a side effect could be skipped as "already loaded"); the cycle graph must never miss an edge the emitted chunks have (or a fold could emit a cyclic graph). Their shared base is `predicted_static_import_targets`: referenced symbol owners, side-effectful direct imports, and the side-effectful runtime flag. It filters transitive side-effect dependencies propagated through a `sideEffects: false` barrel because those do not become imports of the barrel's chunk; retaining them would invent cycles (`optimization/chunk_merging/already_loaded_side_effectful_barrel`).

On top of the base, `entry_export_service_targets` models the imports `register_entry_export_depended_symbols` creates: an entry chunk imports the canonical symbols required by its preserved export interface (plus re-exported ESM wrapper inits), even when no included statement references them. When `preserveEntrySignatures: false` drops an entry signature, a CommonJS wrapper runs the dependencies. For other entries, a binding keeps its service import when its owner or a transitive static dependency has side effects. The walk crosses `sideEffects: false` modules without counting their own effects. `preserveModules` still mirrors every module's interface. The two graphs attach these targets differently. The cycle graph attaches them to the atom hosting the entry module, unconditionally and without a liveness gate: `used_symbol_refs` still grows after the fold (namespace-extraction and facade-elimination replays), so a dead-here export can be live at emission, and hosting-atom attribution only over-approximates. That over-approximation holds only because of the facade edge described next: a facade depends on the chunk hosting its entry module, which is the same atom the service edges were attached to, so every service edge emission hangs on the facade stays reachable as facade → host → target. It used to rest instead on facades having zero static in-degree, which stopped holding once a fold could give a facade modules: folding an atom into an entry chunk whose entry module lives in a shared chunk populates that facade, and so gives it static in-degree. `ReducedChunkGraph` therefore adds the matching outgoing edge on top of the atom graph — every entry chunk whose entry module is hosted elsewhere depends on the hosting chunk, to run it and re-export its interface; without it the fold can produce a chunk cycle that evaluates in the wrong order ([#10734](https://github.com/rolldown/rolldown/issues/10734)). The reachability graph attaches them gated by decision-time liveness — growth is monotone, so a live-here export is guaranteed emitted — and only when the entry module's atom belongs to exactly its own entry, because emission hangs service imports on the entry (possibly facade) chunk, not on whichever shared chunk hosts the module; attaching them to a shared atom would leak the edges into other entries' closures.

A debug assertion in `compute_cross_chunk_links` reconciles the prediction functions against the pass's derived edges on every build: emitted edges must be predicted (modulo emission-owned runtime-helper requests), and a predicted side-effectful _service_ edge must be emitted — those targets exceed `load_dependencies`, so only their liveness gate keeps entry reachability truthful, and the assert validates that the gate mirrors emission. Base-prediction over-predictions are exempt from that direction: they filter the same `load_dependencies` edges the pre-prediction bits reachability trusted, so they are main-parity by construction — constant inlining routinely kills a symbol's import without touching `load_dependencies`, and can even orphan an annotated-side-effectful chunk (`rollup@chunking form@namespace-reexport-side-effect-cache`), on main just as here. Chunks without modules are outside the contract — a husk left by facade elimination or absorption gets no emission edges, and a live empty facade's only edges are the emission-owned facade and service imports, which the bits-closure invariant keeps off any static cycle.

Two accepted residuals. The ungated cycle-graph service edges mean a dead entry re-export can conservatively veto a fold that would have been acyclic — a missed optimization taken in exchange for immunity to post-fold liveness growth; no fixture currently quantifies that cost. And the base prediction's ambiguous branch still filters side-effectful dependencies by decision-time statement inclusion, which the post-fold replays can outgrow — a narrower, pre-existing skew of the same shape, inherited from the original prediction.

Entry reachability follows this graph from the entry's own atom. Under `strictExecutionOrder` no exact prediction is attempted: order lowering can turn linked import records back into `init_*` imports, so the atom edges keep using `dependencies` — an over-approximation that is safe for the cycle check but not for reachability, where extra edges would claim atoms as already loaded that the entry never imports. Entry reachability therefore falls back to the dependent-entry bits (i.e. `load_dependencies` reachability) in that mode, preserving the pre-prediction behavior.

When the reduced bitset would put an atom into a single purely dynamic-imported entry chunk, the reduction is not restricted by `preserveEntrySignatures`. If every dynamic importer only reads a statically-known subset of exports from the namespace (`DynamicImportExportsUsage::Partial`), the extra exports are unobservable and the atom is merged as-is, with no extra intermediate namespace. Otherwise, since we control all dynamic importers of the chunk, we generate a synthetic namespace inside the chunk, and use it as the "imported namespace" in the importer code (`import("./chunk.js").then((n) => n.<ns>)`). We bail out in case of a `then` export, or of a dynamic/external `export * from`. The rewrite also requires bundler-controlled export naming, so it is disabled under `preserveModules` and when `minifyInternalExports` is off.

The scanner treats an exported object-rest binding as a complete namespace consumer, including when a previously awaited namespace is destructured in a later statement. The remaining properties are observable outside the bundle even if the rest binding has no local references. Ordinary exported keys are also retained, while non-exported rest bindings can still narrow the namespace to their statically accessed members. The destructuring expression itself excludes the explicitly named properties from the rest object.

A namespace member call or tagged template passes the namespace to the callee as `this`. In module code, a callee can see that receiver only through `this` (including in nested arrow functions) or a direct `eval`. The scanner records each member name called on a dynamic import's namespace, and marks a binding `NeverReadsThis` when all of these hold: it is a `function` declaration, a binding initialized with a function or arrow expression, or the binding of an anonymous default-exported function or arrow (both also as `(0, fn)`, which DCE emits); its top-level statement reads no `this` inside a function or class; it is never written or redeclared; and its module has no direct `eval`. The link stage keeps the whole namespace (`Complete`) unless every called member resolves to a binding with that flag. Dynamic imports whose target may export `then` also use `Complete`, and remain effectful even when their result is unused, because Promise resolution can call `then` with the namespace as its receiver. An unused top-level `import()` of a module that the user declares side-effect free (`sideEffects`, `treeshake.moduleSideEffects`, or a plugin's `moduleSideEffects`) is still removed, as for a CommonJS module whose `then` the scanner cannot see.

An `import().then(...)` callback with no ordinary parameters can still consume the namespace through a rest parameter or its implicit `arguments` object. A used leading rest parameter keeps the complete namespace. During the existing identifier walk, an unshadowed `arguments` reference keeps the namespace of its nearest ordinary function when that function is the import's fulfillment callback; nested arrows inherit that object, while nested ordinary functions do not. Unused rest parameters and callbacks that do not observe the import result still allow export removal. An `import()` statement that discards its value (`import('./a.js');`) also allows export removal in any scope, and its target still runs its side effects. An arrow function with an expression body (`() => import('./a.js')`) returns the value, so it keeps the complete namespace (`tree_shaking/dynamic_import_discarded_in_function`). A target that exports `then` also keeps the complete namespace, even when the `import()` discards its value, because promise resolution reads `then` and calls it with the namespace as `this` when it is a function.

Every accepted reduction must also keep the regrouped static atom graph acyclic. "Already loaded" does not always mean "already initialized": if a reduced atom is moved into a chunk that statically imports one of its consumers, an ES module cycle can expose uninitialized bindings, including CJS wrapper functions.

The pass checks this incrementally, in `reduced_chunk_graph.rs`. Before this check, the pass rebuilt the chunk graph for every candidate, so its cost was quadratic in the number of atoms ([#11262](https://github.com/rolldown/rolldown/issues/11262)). `ReducedChunkGraph` keeps the chunk graph of the current bits, with one node per distinct bitset. Each node edge records the number of atom edges and facade edges behind it, so a rejected move can take its edges back. A move changes only the edges of the moved atom and the facade edges of three kinds of entry: the entries that the atom hosts, the entry whose chunk loses its last atom, and the entry whose chunk gets its first atom.

Every edge that a move adds starts or ends at the node that receives the atom. So while the graph is acyclic, the move closes a cycle exactly when a path leads from that node back to itself. The check is one search from that node. The only `BitSet` work per candidate is the lookup of the new bits.

We also implemented an incrementally maintained topological order and measured it against this form. That order bounds the search to the nodes between a new backward edge and the receiving node. On the #11262 reproduction, and on shapes where the receiving chunk reaches tens of thousands of nodes, both forms take the same time within noise. The whole pass takes about 50 ms at 2,000 routes with 16,000 atoms, so the simpler search stays.

The predicted graph can start with a cycle. Under `strictExecutionOrder` the graph uses every static dependency, and an ungated service edge can also close a cycle (`code_splitting/dynamic_entry_namespace_keeps_only_dynamic_reads`). A move removes only edges of the node that the atom leaves, so a cycle that avoids that node survives the move. While the graph has a cycle, a move gets a full check only if two conditions hold: the graph has exactly one strongly connected component with more than one node, and the atom leaves a node of that component. The check rejects every other move at once. The decisions are the same as those of the old full check that ran for every candidate.

A manual group chunk and an entry chunk can also import each other with or without the fold (`chunk_optimization/dynamic_already_loaded_manual_group_existing_cycle`). Such a cycle is in the output either way. So when the graph starts with a cycle and every cycle passes through a manual group chunk, the check does not hold those cycles against a move: a move is rejected only when one of the edges it adds lies on a cycle, that is, when the move closes a new cycle. The added edges are the edges of the receiving node that it did not have before the move. An added edge from that node lies on a cycle when its other end reaches the node, and an added edge into it when the node reaches the other end, so the check is one search per added edge. No accepted move closes a cycle, so every later cycle is one of the first ones and the mode stays. A cycle that avoids every group chunk keeps the full check above: under `strictExecutionOrder` such cycles come from the predicted graph, and a fold beside them can move code of a lazy route into an entry chunk (`experimental/strict_execution_order/cjs_reexport_barrel_side_effect_boundary`).

The test oracle rebuilds the graph from the bits of the atoms and uses Kahn's algorithm, so it shares no code with the two searches in the module. One test checks every pair of moves on all small graphs with two entries, including the rollback of a rejected move. One test runs long move sequences that cover node edges with several atom edges behind them, empty nodes, bitsets wider than one word, and the wraparound of the search mark. `ROLLDOWN_CYCLE_FUZZ_CASES=250000 cargo test -p rolldown --lib random_moves_match_a_full_cycle_check` runs the random test on more graphs.

Manual code splitting places its modules after this pass, so a group can take a module out of the chunk that its bits give it. Then the chunk graph has an edge that the cycle graph does not: in `chunk_optimization/dynamic_already_loaded_manual_group_cycle`, `main.js` imports `vendor.js`, which a group takes and which imports `a.js`. A fold of `a.js` into `main.js` makes the group chunk and `main.js` import each other, and `vendor.js` reads `token` before `a.js` declares it. So the groups decide their chunks before the pass moves anything (`plan_manual_groups_for_fold`), with `test`, the tag, size and share filters, `name`, priorities and `minSize` and `maxSize`, and `apply_manual_code_splitting` emits the same chunks (`ManualGroupPlan`). The atoms of the modules in a planned chunk form one node per chunk in the cycle graph, which no move can go to. Every other module moves as without groups: a module that a group's `test` matches but that its `name` or a filter leaves out stays in the chunk of its bits (`function/advanced-chunks/fold-name-fn-leaves-module-out`), and a group that takes nothing changes no fold (`chunk_optimization/dynamic_already_loaded_manual_group_takes_nothing`, `function/advanced-chunks/fold-manual-chunks-takes-nothing`).

The groups run after the pass, so they count shares and split `entriesAware` chunks on the bits without the dynamic entries that the pass drops. The plan must see those bits too, but the pass decides its moves only after the plan. So `fold_without_groups` first runs the pass as it runs when the groups are decided after it: on the atoms without groups, with the same checks that keep an atom where it is (an entry chunk with a strict signature, for one), and with a cycle graph that has no group chunk. With groups, the pass retries no move, so one pass in module order gives the same moves. It writes the bits it gives, and the groups are planned on them. With `minShareCount: 2`, a module that `main.js` loads and also imports lazily has a share count of 1 and stays out of the group (`chunk_optimization/dynamic_already_loaded_manual_group_min_share_count_order`), and an `entriesAware` group makes one chunk for the modules that `main.js` loads, whatever lazy routes also import them (`chunk_optimization/dynamic_already_loaded_manual_group_entries_aware`).

The pass then runs against the cycle graph of the plan, starting from the atoms, edges and reduced bits of the first run (`split_atoms_for_plan`). A module in a planned chunk gets the bits that the plan saw, without a cycle check, since its chunk does not depend on them. Every other module tries the same move as in the first run, if the first run accepted it. A move that the first run rejected can be acyclic once the groups take some of the modules, but nothing here checks the order that it gives: in `chunk_optimization/dynamic_already_loaded_manual_group_rejected_move_order`, `m3.js` moving to the bits of `m5.js` would put `m5.js` after the import of the `vendor` chunk, whose CommonJS module must run after `m5.js`. So the second run only accepts moves that the first run accepted, or rejects them. When a planned chunk takes part of an atom, the rest keeps the place of the whole atom, because a move can need an earlier move to stay acyclic, and only the split atoms and the atoms that import them get new edges. So the second run costs little more than its moves. The two runs can still decide a move differently, because the second cycle graph has the group chunks. Then the plan saw bits that the module does not get, and the pass writes the bits it decides. The plan is still what is emitted, so this adds no cycle. The runtime module gets a node of its own in this cycle graph, as a planned chunk does, because it is extracted into a chunk of its own. In the node of its bits, it adds edges that the output does not have: in `chunk_optimization/dynamic_already_loaded_manual_group_runtime_chunk`, a CommonJS module in the group chunk uses the runtime, so `node.js` moving to the bits of the runtime would close a cycle through the group chunk, and `flag.js` would get a chunk of its own.

The plan is decided only when the pass has work (dynamic entries and groups); otherwise `apply_manual_code_splitting` decides it after the pass, as before. In both cases `test` and `name` run once per group, in `stable_id` order, and the runtime module, the only module placed before the groups, is left out.

When `inlineChunks` is enabled, see `../inline-common-chunks/design.md#keeping-shared-code-available-for-inlining` for when this pass keeps a small shared group out of an entry.

Runtime may participate in this bit reduction, but only as placement metadata. It is extracted into a standalone runtime chunk before manual and normal chunk materialization, so this pass does not assign runtime code to user chunks. Only the cycle graph against the planned group chunks gives it a node of its own (see above).

Already-loaded reduction and common-chunk merging skip graphs with retained top-level await. Final chunk planning handles eligible awaited imports in manual groups.

## Reachability Propagation

`determine_reachable_modules_for_entry()` runs BFS from each entry module, setting `splitting_info[module].bits.set_bit(entry_index)` on every reachable module. External modules are skipped during traversal (they're not `Module::Normal`).

Strict builds first construct a discovery-only wrap-all `OrderWrapState`, including the frozen re-export usage and import overlays real lowering computes. `pre_chunk_init_dependencies()` collects each included module's initialization targets before placement. Included records use the Register gate and `collect_wrapped_esm_init_targets_for_import_record`; excluded records use `transitive_esm_init_targets`, the same retention and path collector that produces the final metadata. This includes modules that keep monolithic initialization. The targets supplement ordinary `load_dependencies`: tree shaking can resolve a binding to its defining module while strict lowering still imports the initializer of an intervening module. If that initializer's targets receive only a lazy entry's bits, importing the initializer also loads unrelated code sharing the lazy entry's output file. Giving those targets the consuming entry's bits keeps the required initialization code shared. The additional target lists are computed once per module, deduplicated, and reused by each entry's BFS. Strict-disabled builds skip this pass.

Before chunks exist, target reachability means that the declaration is included, and same-chunk delegation is unavailable. The excluded-hop walker takes those two predicates from its caller; final metadata and cycle projection supply their existing live-chunk and same-chunk predicates. Namespace inclusion before placement uses the same predicate as `finalized_module_namespace_ref_usage`, without writing the derived namespace flag. Excluded interop routing remains post-chunk because its targets are confined to the importer's own chunk. The pre-chunk collector returns target identities; `FinalEsmInitMetadata` is still computed and sealed after final placement.

Transparent wrappers and excluded pure re-exports with no retained statement, path, execution dependency, or namespace demand contribute no initialization edge. An excluded ordinary import requires importer-local binding demand or a re-exported binding. The broader Project gate is retained only for the existing consumer-local placement routes; it is not used to predict monolithic initialization. This preserves late pure initialization in forwarding cycles while accounting for generated cross-chunk init imports.

A consumer-local barrel's ordinary `load_dependencies` is a bundle-wide union, so using it would give an eager entry the leaves that only a dynamic entry consumes. Incoming consumer records use the same resolver to select only their leaf modules and CJS carrier importees. Processing a non-entry consumer-local barrel marks the waypoint reachable, queues any directly nested consumer-local waypoints, skips its module-wide dependency union, and recursively queues only effectful carriers. A user or dynamic entry whose module is itself such a barrel keeps full traversal because importing that entry observes its complete namespace.

The resulting entry bits place each carrier in the same chunk as its CJS importee. Later order lowering assigns the carrier's synthetic statement to that chunk, while the carrier symbol still belongs to the re-exporting module for binding identity. Symbol assignment and deconfliction therefore use the synthetic statement's explicit chunk rather than assuming that every declared symbol is hosted by its owner module. CJS namespace merging and lazy-init transfer skip these carrier records because moving or coalescing their require sites would destroy the per-record route boundary.

After all entries are processed, each module's `bits` encodes which entries can reach it:

```
shared.js:    bits = 1111  (reachable from all 4 entries)
parser-a.js:  bits = 1010  (reachable from entries 1 and 3)
entry-a.js:   bits = 0001  (only reachable from entry 0)
```

This is equivalent to Rollup's "dependent entry set" and esbuild's `EntryBits`. The key insight is that modules with identical `bits` have identical loading requirements — they're always needed together, never separately — so they belong in the same chunk.

## Chunk Creation

After reachability propagation, `split_chunks()` assigns modules to chunks by their `bits` pattern:

1. Entry chunks already exist from `init_entry_point()` with their single-bit patterns
2. For each non-entry module (iterated in `sorted_modules` order), look up `bits_to_chunk[module.bits]`
3. If a chunk exists for that pattern, add the module to it
4. Otherwise, create a new `Common` chunk

Modules with the same reachability pattern always land in the same chunk. This is the core invariant that guarantees zero code duplication — a module is emitted exactly once, in the chunk matching its reachability fingerprint.

## Chunk Optimizer

Without optimization, the BitSet approach can produce many small common chunks (one per unique reachability pattern). For example, 10 entry points with varied sharing patterns could produce dozens of tiny chunks. This is the main drawback of the pure BitSet approach that webpack's heuristic system avoids.

The chunk optimizer reduces chunk count by merging common chunks back into entry chunks when safe. It operates on a temporary `ChunkOptimizationGraph` to test merges without modifying the real chunk graph.

### Common Module Merging (`try_insert_common_module_to_exist_chunk`)

For each common chunk, translates its `bits` to chunk indices (bit positions directly map to `ChunkIdx`), then tries to merge it into one of those entry chunks. Merging is skipped if it would:

- **Create a circular dependency between chunks** — checked via BFS in `would_create_circular_dependency()`. This is stricter than Rollup (which warns but allows cycles) and matches esbuild's enforcement of acyclic static chunk graphs.
- **Change an entry's export signature** — when `preserveEntrySignatures: 'strict'`, adding modules to an entry chunk would expose symbols that the original entry didn't export. Only an export whose _canonical_ symbol is owned by one of the merged modules counts: a chunk exports the symbols it declares, so a re-export barrel resolving its names to symbols living elsewhere is served by whichever chunk holds those owners, and folding the barrel in adds nothing.
- **Pollute dynamic-import namespaces** — dynamic entries that form static cycles are not merged asymmetrically when a non-target pending entry module has observable exports. The check uses linked export metadata, so re-export-only entries (`export * from ...`) are treated the same as direct named exports.

The temporary graph includes entry-export service dependencies from `entry_export_service_targets`, including those of empty entry facades. These use the same preserved-entry rules as cross-chunk linking and assume every registered export is live, because later inclusion replays can add uses. Otherwise an empty re-export entry can absorb a common chunk before its eventual export imports reveal a cycle (#11068).

The namespace guard checks only the other pending entry modules. Other merged modules can still add keys to the namespace of a dynamic entry. [Dynamic Entry Namespaces](#dynamic-entry-namespaces) handles those keys after the merge.

The trade-off of merging: entry chunks may include modules that not all consumers of that entry need. This adds a small amount of unnecessary code loading but significantly reduces chunk count and HTTP requests.

For chunks shared only by dynamic entries, the optimizer does not infer a merge target from dynamic-import reachability alone. Sibling dynamic imports from the same loaded entry can be requested independently, so "the entry can reach both chunks" does not prove either dynamic chunk is already loaded before the other. In that case, Rolldown keeps a separate common chunk unless the existing static-import merge-target check proves a safe target.

With multiple inputs and manual code-splitting groups, the common-chunk optimizer can skip allocating a chunk for a single ESM re-export barrel. Each importer must be the entry module of its input chunk and remain that chunk's only module after pending common-chunk assignments. All of its source imports must be static imports of the barrel, and a live binding or an inlined constant must already load the same named chunk. Every effectful module that the barrel directly re-exports from must belong to that chunk and precede the barrel in execution order. Removing the entry's sole source import target preserves the order of its surviving imports. The optimizer does not skip the barrel's chunk when the group chunk can reach it through imports, or when the barrel keeps code, legal comments, or an explicit `moduleSideEffects: 'no-treeshake'` marker.

### Facade Elimination (`optimize_facade_entry_chunks`)

Dynamic/emitted entries can become empty facades when all their modules are pulled into other chunks by the optimizer. The optimizer identifies these and either:

- Merges the facade into its target chunk
- Marks it as `Removed` in `post_chunk_optimization_operations`

For a removed dynamic facade whose namespace is only observed through known dynamic-import reads, dependency inclusion and the module finalizer both select names with `LinkingMetadata::dynamically_read_export_names`. They borrow the link-stage dynamic-import usage map, which is immutable during generation. With partial namespace use, an interface recorded by order lowering takes precedence over that set. Full-namespace consumers keep the complete interface. Global symbol liveness also includes static importers' reads and cannot determine the dynamic namespace's interface.

A **user-defined** entry can likewise become an empty facade when manual code splitting (a `codeSplitting` group, possibly via `entriesAware` subgroup merging) places its module into a common chunk. Folding that common chunk back into the entry chunk is only safe when the chunk does not also hold **another user-defined entry's module**. Otherwise the sibling entry would be forced to import this entry chunk just to reach its own module, and loading it would eagerly run this entry's top-level `init_*` — leaking its side effects into the sibling (visible under `strictExecutionOrder`). In that case the facade is kept so each entry imports the shared (wrapped) chunk and runs only its own `init_*`. See [#9463](https://github.com/rolldown/rolldown/issues/9463).

With `strictExecutionOrder` disabled, a static ESM user entry with a strict signature and an empty facade can absorb its automatic common chunk when its peers only re-export from that entry and `can_module_be_facade` predicts that other chunks read only the entry's public exports. The moved modules must be unwrapped, have statically known exports, and resolve every static request within the common chunk. An external request or a live statement with `import.meta`, non-static `import()`, or a dummy `require` record keeps the implementation in its original chunk.

A **dynamic** entry whose module a `codeSplitting` group captures is folded the same way when the group chunk holds no other entry module and other chunks import from it only exports of the entry module: the group's modules move into the entry chunk, which takes the group's name. The chunk keeps the entry module as `facadeModuleId`, stays `isDynamicEntry`, and `import()` resolves to the chunk itself rather than to a simulated namespace. This is Rollup's `canModuleBeFacade` rule, so the fold adds no key to the namespace (`function/advanced_chunks/group_dynamic_entry_facade_reexport`). A group from which another chunk imports any other binding, such as a shared dependency (`group_dynamic_entry_facade_shared_dep`; in `code_splitting/facade_elimination_with_shared_cjs_dep`, `en_US` folds and `ar_EG`, whose group holds a CommonJS module that `en_US` also imports, does not), and a group that holds several entry modules keep the facade-elimination path and its simulated namespace. `bindings_imported_from_other_chunks` predicts the imported bindings from the imports of the modules instead of running the cross-chunk link pass. It does not know which imports tree-shaking or constant inlining drops, or which namespace imports read only some members, so it can keep the facade-elimination path where Rollup folds. The folded chunk also takes over the group's `chunk_reason_type`, so the runtime placement does not make it the runtime host for other consumers, as it does not choose the group chunk; the helpers that those consumers import would otherwise be keys of the namespace (`group_dynamic_entry_facade_runtime_host`).

An entry chunk that absorbs a common chunk can contain dependencies that execute before the entry module and supply static imports to other chunks. `assign_chunk_exec_orders` therefore keys an entry chunk that holds its entry module on the earlier of its entry module and its first non-runtime module. The key matters wherever chunk imports keep the `exec_order` sort (see [Chunk Import Order](#chunk-import-order)). In `function/advanced_chunks/user_entry_absorbs_group_keeps_import_order`, the `group-c` chunk has two lead modules and imports the merged `other.js` chunk (holding `a.js`) and `group-b.js`; keyed on `other.js`, the merged chunk would sort after `group-b.js` and `b.js` would run before `a.js`. An entry chunk whose entry module is in another chunk keys on its entry module. A group with `includeDependenciesRecursively: false` can take the entry module and leave its dependencies in the entry chunk, which then imports the group chunk; keyed on those dependencies, the entry chunk would sort before the group chunk in the imports of other chunks, and when the two chunks import each other the group chunk's modules would run before those dependencies.

### Dynamic Entry Namespaces

`import()` of a pure dynamic entry must give the namespace of its entry module, with no other keys. Two merges can put modules of other entries into the chunk of a pure dynamic entry: `try_insert_common_module_to_exist_chunk`, and a plain merge of the [already-loaded analysis](#dynamic-already-loaded-analysis). Then other chunks can import bindings from that chunk. The chunk exports these bindings under internal names, and they become extra keys of the namespace ([#11397](https://github.com/rolldown/rolldown/issues/11397)).

Both merges record the target chunk as a candidate. Initial assignment can also put a re-exported binding in another dynamic entry's chunk when the importers of a barrel read only some of its exports. Cross-chunk linking records the barrel's re-exported bindings as dependencies, so `find_leaking_dynamic_entry_namespaces` (`dynamic_entry_namespace.rs`) also checks the pure dynamic entry chunks that provide such bindings (`issues/11397_unmerged_entry_namespace`). The check runs on the layout after facade elimination and before runtime placement. A kept empty facade can still import a re-exported binding (`issues/11397_unmerged_entry_namespace_merge_common_chunks_off`). The check removes a candidate in each of these conditions:

- The entry module is CommonJS. In ESM output, `import()` of it gives `__toESM(m.default)`. In CJS output, it gives `__toESM(require(...).default)`, or `__toESM(require(...))` when the chunk exports only a default. So the other exports of the chunk are not keys of the result. An extraction would read `n.require_xxx()`, and in CJS output the chunk does not export that wrapper (`issues/11397_cjs_entry_target`).
- All known uses of the namespace read exports of the module (`dynamic_entry_partial_usage_allows_plain_merge`).
- The entry already has an extracted namespace.
- The entry cannot use an extraction (`dynamic_entry_extraction_skip_reason`, below).

The check does not read `preserveEntrySignatures`. The option applies to user-defined entries, and the chunk of a pure dynamic entry has no setting (`preserve_entry_signature` is `None`). Rollup also ignores the option for a pure dynamic entry. Vite builds set it to `false` (client) or `allow-extension` (SSR). The automatic test variants cover `strict` and `allow-extension`, and `issues/11397_preserve_entry_signatures_false` covers `false`.

Most builds have no candidate left. Otherwise the function runs the link pass one time, read-only, like `predicted_static_import_edges`. The link pass keeps a namespace object only when its module has `namespace_included`, and `finalize_chunk_plan` makes that decision later. So the function makes the decision for the current layout, and it restores the old flags after the check. Without the decision, the check cannot see a chunk that exports a namespace object to another chunk (`issues/11397_cycle_cjs_init_order`). A candidate leaks when `chunk_exports_internal_symbols` finds a live exported symbol that is not a canonical public export of the entry module. `preserve_strict_entry_signatures` uses the same function for strict user entries.

For each leaking entry, `apply_dynamic_entry_namespace_extractions` replays inclusion to extract the namespace on the entry chunk itself. The already-loaded analysis uses `include_dynamic_entry_namespace_extractions` when it extracts a namespace at the time of the merge (`ApplyWithNamespaceExtraction`). The function registers the entry in `common_chunk_exported_facade_chunk_namespace` and includes the simulated namespace and `__exportAll`. The `__exportAll` flag of the chunk makes the chunk a runtime consumer.

The importers then read the namespace export: `import("./form.js").then((n) => n.t)` (`issues/11397`). The chunk stays an entry chunk, so the chunk sort key, the chunk import ranks and the lazy-init roots do not change. This is the Rollup rule: `generateFacades` adds the module namespace to the chunk when the chunk cannot be the facade of the module. Rollup never adds a facade file for a pure dynamic entry. Only a module that is also a user or emitted entry can get one.

An empty ESM facade can survive chunking, for example when top-level `await` prevents chunk merging. If eager static code already uses the entry module's namespace object and a dynamic importer can observe that object, the facade re-exports it from the implementation chunk. Rewritten `import()` calls still load the facade, then read that shared namespace instead of returning the facade's own namespace. This retains the evaluation boundary and keeps static and dynamic namespace reads reference-equal.

Two kinds of entries cannot use an extraction, so their `import()` can still give extra keys, as before:

- An entry that exports `then` or has dynamic exports (`dynamic_entry_supports_namespace_extraction`). An `export *` of an external module gives dynamic exports, also through a barrel. Later, `find_entry_level_external_module` moves such an `export *` to the chunk and clears `has_dynamic_exports` of the barrels. So the skip reason also reads `entry_level_external_module_idx` of the chunk, and the debug assertion sees the same reason after that step (`issues/11397_external_star_barrel`).
- An entry that re-exports a CommonJS property (`export { value } from './a.cjs'`). The chunk export `var value = import_a.value;` reads the property one time, when the chunk runs. The getter of an extracted namespace reads the property each time, so a later write to the CommonJS module would change the value (`issues/11397_cjs_reexport_timing`). In ESM output, the getter could read that snapshot variable. But CJS output has no such variable, and a static `import *` reader in the same chunk uses the same namespace object. This rule does not apply to a re-export from an external module, so the check skips an alias whose namespace belongs to an external module. In CJS output, such a binding is a property read too (`node_path.sep`), but its chunk export is already a getter (`issues/11397_cjs_external_reexport`).

Runtime placement and order lowering can also add exports. `debug_assert_dynamic_entry_namespaces` checks the rule on the final links in debug builds, and the test suite finds a gap. A release build keeps the extra keys in such a case.

The assertion skips two layouts that the check does not cover. In both, `import()` can still give extra keys, as before:

- A group with `includeDependenciesRecursively: false` takes the entry module and leaves its dependencies in the chunk of the entry. That chunk then exports them to the group chunk. The manual code splitting guide documents this (`issues/11155`).
- When `preserveEntrySignatures: false` drops the signature of an entry with no CommonJS wrapper, `register_entry_export_depended_symbols` still imports bindings whose owners have direct or transitive static side effects. A CommonJS wrapper runs its dependencies without these imports. When only the chunk of a dynamic entry holds such a binding, that chunk exports it, and the entry chunk imports that chunk statically (`optimization/chunk_merging/already_loaded_entry_reexport_service_edge`).

### Runtime Module Placement

When code splitting is enabled, the runtime module is assigned before manual and normal module chunking into a dedicated common chunk. This chunk uses normal chunk naming and is not registered in `bits_to_chunk`, so other modules with the same reachability bits cannot be grouped into it. Manual chunking also treats the runtime as already assigned, including during recursive dependency collection. The normal chunking and common-chunk merging passes therefore operate on user modules without carrying runtime-specific exceptions.

When code splitting is disabled, Rolldown does not extract a standalone runtime chunk. The runtime remains in the single output chunk, which preserves the single-file formats such as IIFE and UMD.

This standalone-first placement is the correctness baseline. Runtime helper consumers import helper symbols such as `__exportAll` from whichever chunk contains the runtime. If the runtime is co-located with a chunk that already has a forward static path to one of those consumers, the helper import can close a static cycle. See [#8989](https://github.com/rolldown/rolldown/issues/8989) for the canonical shape:

```
chunk(node2) ──forward──> chunk(node3) ──forward──> chunk(node4)
     ▲                                                   │
     └──────── helper edge after facade elim ────────────┘
```

After chunk optimization, `try_merge_runtime_chunk()` can fold the standalone runtime chunk into an existing live chunk when that is proven safe. It computes the runtime consumer set from:

```
consumer_chunks = (non-removed chunks with non-empty depended_runtime_helper)
                ∪ chunks whose included statements reference runtime-owned symbols
                ∪ chunks containing modules that depend on the runtime module
                ∪ chunks containing wrapped modules or side-effectful runtime dependencies
                ∪ caller-supplied additional consumers
```

The additional-consumers channel carries demand that only the caller can see: facade-elimination consumers during chunk optimization, and order-introduced consumers during the post-order-lowering fold below.

Most runtime-helper dependencies are known at link time, before chunking, so this consumer set is usually complete as soon as chunks exist. Facade elimination is the exception: collapsing a facade into its target chunk can add a helper edge that did not exist during early chunking, through one of two `wrap_kind`-gated paths in `optimize_facade_entry_chunks`:

- **`WrapKind::Esm` / `WrapKind::None`** — the dynamic `import()` site still expects a namespace object, so the eliminated module's simulated namespace is materialized (`include_symbol(namespace_object_ref)`) and `__exportAll` (`RuntimeHelper::ExportAll`) is inserted into the target chunk's `depended_runtime_helper`. A module without module syntax (`ExportsKind::None`) also has a namespace statement (`create_exports_for_ecma_modules`). Without it, `include_symbol` includes no declaration, and the renamer does not deconflict the printed namespace (#11255).
- **`WrapKind::Cjs` / `WrapKind::Esm`** — the `require_xxx` wrapper (`wrapper_ref`) is included, which transitively pulls whatever helpers the wrapper needs — commonly `__toESM` (`RuntimeHelper::ToEsm`) and `__commonJSMin` (`RuntimeHelper::CommonJsMin`) — via normal inclusion propagation.

A `WrapKind::Esm` facade hits both paths.

A chunk only _consumes_ the runtime once it carries a non-empty `depended_runtime_helper` (or references a runtime-owned symbol). So in a build that needed no helpers at link time, _no_ chunk consumed the runtime — and one of the paths above can create the very first consumer _after_ early chunking has already placed the runtime standalone. To keep that placement decision sound, the pass restores the inclusion metadata it just mutated, (re)materializes the standalone runtime chunk, and re-runs `try_merge_runtime_chunk` with these newly added consumers (the final bullet of the consumer set above).

The two bitset steps below compare chunks against a runtime bitset. This bitset must cover every runtime consumer. The bits of the runtime module cover only the consumers that exist at link time. Facade elimination can later add a consumer, and entries that are not in these bits can load it. If the host has only the link-time bits, those entries load the host only to get helpers. Then those entries also run the side effects of the host (`code_splitting/runtime_host_loaded_by_late_consumer`). In `issues/11351`, the link-time bits contain only the bit of `other.js`, an entry from `this.emitFile({ type: 'chunk' })`. `dep.js` becomes a consumer only after facade elimination.

So `runtime_bits_covering_consumers` adds to the bits each consumer entry that can start while the host is not loaded. `entries_loaded_after` finds the other entries with a fixpoint loop over the dynamic entries. An entry is in its result in one of these conditions:

- The entry is in the link-time bits. The entry loads the host itself.
- The entry is a dynamic entry with at least one included `import()` site. Each of these sites is in a chunk that only entries in the result load. Thus the entry can start only after one of those entries loads the host.

The second condition keeps the dynamic-entry pruning of the [already-loaded analysis](#dynamic-already-loaded-analysis). Without it, a consumer chunk that the host's entries load only through `import()` would add its entries to the bits. The runtime would then go into a standalone chunk instead of a safe host (`code_splitting/issue_5276`).

A bitset host can also change the evaluation order. A consumer that does not import the host yet must import it for the helpers. Then the host runs before that consumer, also when the source runs the consumer first. In `code_splitting/runtime_host_consumer_order_tree_shaken_import`, the `common.js` chunk has the bits of all consumers. Entry `c` imports `namespace.js` before `common.js`, and `namespace.js` sets a global that `common.js` reads. If the runtime goes into the `common.js` chunk, the `namespace.js` chunk must import that chunk for `__exportAll`. Then `common.js` runs first and reads the global before `namespace.js` sets it.

So when `strictExecutionOrder` is off, `runtime_host_keeps_consumer_order` accepts a bitset host only if each consumer agrees with one of these conditions:

- The consumer is the host.
- The code of the consumer already imports a module of the host. `chunk_imports_chunk` checks this with the same kept imports as the import order walk (see [Chunk Import Order](#chunk-import-order)). The helpers then join that import. Only an import that tree shaking keeps counts. In `code_splitting/runtime_host_consumer_order_tree_shaken_import`, `dead.js` in the `namespace.js` chunk imports `marker.js` of the `common.js` chunk, but only for a function that tree shaking removes. The `namespace.js` chunk does not import the `common.js` chunk, so the runtime must not go there.
- Only late dynamic entries load the consumer. A late entry is in the result of `entries_loaded_after` for the link-time runtime bits, but not in these bits. A late entry starts only after an entry in the link-time bits loads the host. So the host runs before the consumer.

If no bitset host passes this check, the cascade tries the consumer dominator next. The strict path does not need this check, because the order plan wraps the modules whose order matters.

The cascade calculates the covering bits and the late entries only after the sole-consumer step. A sole consumer does not need them: the covering bits add only the runtime bits to that host. `runtime_bits_covering_consumers` and `runtime_host_keeps_consumer_order` share one copy of the late entries. This copy is `late_entries` in `try_merge_runtime_chunk`. `late_runtime_entries` calculates it when a check first needs it. The order check runs only on the first bitset host that the cascade finds. If a sole live chunk has the bitset, no other chunk has it, so the common-chunk search can only find that chunk again.

A chunk containing a deferred initializer can be the sole consumer of a runtime helper even when another chunk calls that initializer. If the proposed host is already in a static chunk cycle, the call can reach its hoisted initializer before the host assigns the helper. The runtime stays in its own chunk and evaluates ahead of the cycle. Size-based manual groups and entries-aware subgroup merges can both produce this layout.

The merge target must not create a static cycle or force unrelated entry chunks to execute just to access helpers. Candidate targets are tried in compactness-preserving order: a sole runtime consumer, a sole live chunk with the runtime bitset, a live common chunk with the same runtime bitset, then a consumer-set dominator. Every host of the full cascade, the sole consumer included, must also keep the evaluation order of the chunks that import it (`runtime_host_keeps_evaluation_order`, below). The caller selects how deep this cascade may go (`RuntimeMergeCascade`): both merge attempts during chunk optimization use the full cascade, while the post-order-lowering fold below stops after the sole-consumer step. Manual code splitting / advanced chunk group chunks may host runtime only when that chunk is the sole runtime consumer; otherwise their contents are user-directed grouping output, and absorbing the runtime would make unrelated chunks load the group for helpers. Chunks containing top-level await, or a dependency on top-level await, are runtime hosts only when they are the sole runtime consumer; otherwise a dynamically imported chunk that statically imports its awaiting importer for helpers can produce an unsettled async module cycle.

A host exports the helpers to the other consumers, and these exports change the signature of an entry chunk. So `runtime_merge_preserves_target_signature` rejects an entry with a fixed signature when the host has other consumers. The signature is fixed when its setting is `strict`. It is also fixed when the setting is `exports-only` and the entry has exports or dynamic exports (`has_dynamic_exports`). An entry from `this.emitFile({ type: 'chunk' })` is a user-defined entry too. Its signature comes from its `preserveSignature` option, or from `preserveEntrySignatures` when the plugin does not set that option.

In `issues/11351_dynamic_import`, only the emitted `other.js` loads `lazy.js`. So `lazy.js` is a late entry, and the chunk of `other.js` has the covering bits. But `other.js` has exports, so its signature is fixed. Thus `runtime_merge_preserves_target_signature` rejects that chunk, and the runtime stays in its own chunk, as for an `input` entry ([#11351](https://github.com/rolldown/rolldown/issues/11351)).

A pure dynamic entry chunk has no fixed signature, but its exports are the keys of the `import()` namespace. So `runtime_merge_preserves_dynamic_entry_namespace` rejects a pure dynamic entry chunk with other consumers when code can see its namespace and the importers do not read an extracted namespace. The bitset hosts and the consumer dominator use this check. In `issues/11397_runtime`, the runtime then stays in its own chunk. An entry that cannot use an extraction keeps the host, because its chunk keeps the other extra keys. Rollup keeps the helpers in such a chunk and adds the namespace to it. That needs the extraction decision at the time of the runtime placement, which comes after the extraction step.

If this check ignores emitted entries, the chunk of `other.js` becomes the host. Then `preserve_strict_entry_signatures` splits that chunk into a facade and a common chunk. When entries and chunks both use the `[name].js` file name pattern, the emitted entry gets the name `other.js`. The common chunk then gets the name `other2.js`.

A chunk that hosts the runtime module gets chunk `exec_order` 0, because `assign_chunk_exec_orders` keys a common chunk on its first module and the runtime module has `exec_order` 0. `sort_chunk_importees` (see [Chunk Import Order](#chunk-import-order)) then puts the host first in every import list, and the source order walk moves back only the importees that it ranks. An importee that the walk does not reach keeps its position and runs after the host. So `runtime_host_keeps_evaluation_order` sorts the imports of each chunk that imports the host twice, with the `exec_order` of the standalone layout and with the host first. When the two sorts differ, it walks the imports from that chunk depth first with each sort (`chunk_evaluation_order`), and accepts the host only when both walks give the same evaluation order. For example, a host that moves before a chunk that it imports itself still evaluates after that chunk. The importers and their imports come from `predicted_static_import_edges`, which also has the imports that the walk does not reach. An entry chunk skips the runtime module in its key (`assign_chunk_exec_orders`), so it does not move while it stays an entry chunk. In `code_splitting/runtime_host_import_order_namespace_import`, `namespace.js` imports `init.js` through a package without side effects and reads it as `marker.initValue()`, so the walk does not rank the chunk of `init.js`. The chunk of `common.js` is the bitset host and the dominator, but with the runtime inside it would move before the chunk of `init.js` in `c`, and `common.js` would read a global before `init.js` sets it. The runtime stays in its own chunk, as on `main` before the host checks. The check needs the chunk orders of the standalone layout, so `try_merge_runtime_chunk` runs `sort_chunk_modules` and `assign_chunk_exec_orders` before the cascade, and `generate_chunks` runs both again on the final layout. The strict path models the chunk `exec_order` in its order analysis and skips the check. The post-order-lowering fold skips it too: `renumber_live_chunks` keeps the orders of the chunks, so the host does not move. In debug builds, `compute_cross_chunk_links` asserts the rule on the final links, so a gap in the predicted edges shows up in the test suite.

A chunk that imports the runtime chunk for helpers imports the host instead, and the walk does not rank that import either. When the chunk already loads the host through its other imports, the helper import can run the host earlier. So `runtime_host_keeps_evaluation_order` also walks these chunks, with the host as an importee in the hosted sort. The walks include the external imports in the order of `interleave_static_imports`, which writes a chunk import without a rank before the external imports. A chunk that does not load the host yet starts to load it for the helpers. Every consumer already loads a dominator host through kept imports (see below), and the bitset checks decide whether the load of a bitset host is safe. In `code_splitting/runtime_host_dominator_consumer_order`, the chunk of `lib.js` is the dominator of the runtime consumers. Entry `a` loads it through `shared.js`, after the chunk of `setup.js`. With the runtime inside, `a` would import it first for `__exportAll`, and `lib.js` would run before `setup.js`. The runtime stays in its own chunk. The check also covers an entry chunk host. Such a host keeps its `exec_order`, so the imports that a chunk already has keep their order, but a helper import of the host takes that `exec_order` position. In `code_splitting/runtime_host_entry_consumer_order`, the entry `lib` comes first in `input`, so the helper import would also go before the chunk of `setup.js` in `a`. In `code_splitting/runtime_host_external_consumer_order`, `a` imports the external `setup` first, and the helper import would go before it. A chunk that only dynamic entries load after the host has run (`entries_loaded_after`) cannot run the host earlier, and the check skips it. In `code_splitting/runtime_host_dynamic_consumer_order`, entry `x` imports `lib.js` and then `import()`s `a.js`, so the runtime stays in the chunk of `lib.js`.

The standalone layout must omit the new helper import even when the host chunk looks side-effect-free. A module can read mutable state without producing side effects. In `runtime-host-loading.test.ts`, moving `__exportAll` into `read.js` would make the barrel import `read.js` before it assigns `globalThis.ready`. The exported value would capture `unset`, and a later `import()` would observe that value. Including the helper import in both layouts would hide the change in order.

`preserve_strict_entry_signatures` in `finalize_chunk_plan` runs after the merge. It can turn an entry chunk that hosts the runtime into a common chunk behind an entry facade (`create_entry_facade`). Then the host keys on the runtime module and moves to the front of the import lists, and nothing checks it again. In `rollup@chunking form@entry-point-without-own-code` and `rollup@chunking form@namespace-reexports`, the host moves before a chunk that it imports itself, so the evaluation order stays the same, and the debug assertion accepts it. A harmful case fails the assertion in the test suite. A check of such a host belongs at the `try_merge_runtime_chunk` call after `preserve_strict_entry_signatures`, but no code does it yet.

Every consumer imports the dominator for helpers, so the dominator search follows only the static imports that the output keeps (`push_kept_static_importees`, the rule of `chunk_import_ranks`), through still-live chunks, and skips dynamic imports. Every consumer already loads such a dominator, so the helper import adds no chunk load. `runtime_host_keeps_evaluation_order` checks that the helper import does not load it earlier (see above). `predicted_static_import_targets` is not usable here: it also follows an unused import of an entry module without side effects, and the output does not have that import. In `code_splitting/runtime_host_dominator_tree_shaken_entry_import`, `c.js` and `logger.js` import the entry `consumer.js` only for a binding that tree shaking removes. If the search followed these imports, `consumer.js` would host the runtime, and entry `a` would load its external import `server-only` through the helper import of `logger.js`.

The search does not follow an import that tree shaking removes either. A consumer that reaches a chunk only through such an import does not load it, and a helper import would load it before the other imports of the consumer. In `code_splitting/runtime_host_dominator_reads_global`, `e2` reaches the chunk of `p2.js` only through the removed re-export of `v2` in `r1.js`. With the runtime in that chunk, `e2` would import it for `__name` first, and `p2.js` would read `ready` before `p0.js` sets it. `code_splitting/runtime_host_dominator_reads_global_package` is the same graph with `p2` in a package that declares `"sideEffects": false`, and `p2` also sets a global, so only the declaration made its chunk look harmless to load. The declaration allows dropping `p2` when it is unused, not running it earlier. In `issues/10543`, `lab.cjs` reaches `w.js` only through the removed import of `system.js` in `top.js`, so the runtime stays in its own chunk.

The cycle check follows every static import record, also `require()` records and the records that tree shaking removes. A cycle check must not miss an edge that the output has, and an extra edge only keeps the runtime standalone.

Before moving the runtime, every candidate path rejects a host containing a module whose ID ends in `.d.ts`, `.d.mts`, or `.d.cts`, including the sole-consumer path. Declaration plugins such as `rolldown-plugin-dts` reconstruct types from fake JavaScript in `renderChunk` and discard unrecognized generated statements. Hosting runtime there would delete the helper definitions and could make ordinary JavaScript chunks import a declaration file. If the selected host contains a declaration module, the runtime stays standalone; this matches the declaration exclusion for inline common chunks. `packages/rolldown/tests/behaviors/runtime-declaration-host.test.ts` covers all three suffixes with sole and multiple runtime consumers.

- **Safe target found** → runtime moves into that chunk, and the empty standalone runtime chunk is marked removed.
- **No safe target** → keep the standalone runtime chunk. Runtime imports that resolve only to externals are ignored for chunk-cycle checks; live internal runtime imports keep the runtime standalone instead.

With `inlineChunks` enabled (`maxSize > 0`), `try_merge_runtime_chunk` returns before any of this: the registry demand that feature registers on every reading file (`insert_runtime_helper_demand`) appears after every merge proof has run, so the standalone runtime placed above is final, and the post-order-lowering fold below is skipped for the same reason. See `internal-docs/inline-common-chunks/implementation.md`.

### Post-Order-Lowering Runtime Fold (`ensure_runtime_module_for_order_wraps`)

Order lowering can invalidate the placement the merge above decided. Synthetic wrappers and importer overlays add helper demand that lives only in `OrderWrapState`, never in link-stage metadata, so a chunk with no pre-lowering demand can become a consumer — and that new consumer may sit in a static cycle with the runtime's current host. `ensure_runtime_module_for_order_wraps` therefore restores the standalone-first baseline when code splitting is enabled: a runtime co-hosted in a user chunk is evicted into a fresh standalone chunk, and a runtime that was never placed is materialized standalone. (With code splitting disabled, the single-chunk placement above stands.) Both paths re-derive every live chunk's `exec_order` from its current lead module (`assign_chunk_exec_orders`). A fresh runtime chunk otherwise keeps its default `u32::MAX` order. After eviction, the former host would retain the order derived from the runtime module (`exec_order` 0), placing it and its external imports ahead of chunks that execute before it. These (re)minted chunks carry synthetic all-live-union bits so they sort and name as a universal source; the bits are not reachability facts.

Eviction changes chunk order and helper-import edges, so on-demand analysis must observe the standalone runtime before selecting wrappers. The entry-facade edge query also needs the runtime placed so it can resolve helper symbols to their chunk.

The caller folds the runtime after lowering and facade creation, when `OrderWrapState` contains the complete helper demand and the runtime's consumer set is final.

Evicting unconditionally would permanently split layouts the pre-lowering merge had already proven safe (#10294). So every exit of the pass — standalone runtime kept, co-hosted runtime evicted, runtime newly materialized — re-runs `try_merge_runtime_chunk` against the post-lowering consumer set (`fold_runtime_chunk_after_order_lowering`). The order-introduced consumers come from `OrderWrapState::runtime_helper_consumer_chunks`: a synthetic `init_*` declaration consumes helpers in its assigned chunk, and an importer overlay consumes them in the importer's chunk, where its lowered import glue renders. They are passed through the additional-consumers channel; pre-lowering demand is re-scanned by the merge itself, so the proof sees the full post-lowering consumer set. The standalone-kept exit re-runs the proof too, because entry-facade restoration during lowering can tombstone chunks the pre-lowering merge counted as consumers — a sole consumer may exist only now.

The fold is deliberately narrower than the optimization-time merge:

- **Sole-consumer host only (`RuntimeMergeCascade::SingleConsumerOnly`).** Exec order and the order-wrap plan are already fixed. Any other host would create or reorder chunk-evaluation edges the order analysis never modeled: a dominator merge turns transitive reachability into a direct helper import whose exec-order sort position can hoist the host past sibling imports, and a bitset host can gain a brand-new consumer edge. Merging into the sole consumer only removes that consumer's edge to a runtime-only chunk — no new edges, no reordering.
- **ESM output only.** Other formats, CJS included, keep the standalone or evicted layout. The gate was added because `compute_cross_chunk_links` gave every ESM-exports entry chunk in CJS output a speculative `__toCommonJS` demand that was invisible at fold time. That demand no longer exists, so the gate is now only a scope limit: removing it changes runtime placement in CJS output and needs its own check.
- **No bits union.** The full cascade unions the runtime chunk's bits into the host so bits stay an exact reachability record. Here the runtime chunk's bits are the synthetic all-live union above; folding them in would widen the host's bits, which is user-visible through bits-derived chunk names. The sole-consumer host keeps its own bits.

**Regression coverage:** `crates/rolldown/tests/rolldown/issues/9463/` and `issues/9463_plain_group/` — the runtime folds into the sole consumer `common~a~b~shared` instead of shipping as a helper-only chunk, in both config cells; `issues/10265/` and `optimization/chunk_merging/dynamic_entry_merged_in_user_defined_entry/` — the only demand is order-introduced (synthetic `init_*` wrappers), and the runtime folds into the chunk hosting them, while the latter's cjs cells pin the ESM-only gate by keeping the standalone `rolldown-runtime.js`; the `function/experimental/strict_execution_order/` snapshots pin the folded layouts under wrap-all and on-demand wrapping (`top_level_await_syntax` pins the TLA sole-consumer case).

### Unused-Runtime Sweep (`sweep_unused_runtime_module`)

Tree-shaking includes runtime helpers at link time, before chunks exist, and some of its reasons are pessimistic: a star re-export chain ending at an external module registers `__reExport`/`__exportAll` demand that only chunking can invalidate. `find_entry_level_external_module` performs that walk-back. It flattens the chain to chunk-level `export * from '<external>'` statements and re-propagates `has_dynamic_exports` to `false` through transitive star importers (see `../external-star-exports/implementation.md`). Then `finalized_module_namespace_ref_usage` drops the namespace objects that only served the chain. The finalizer consequently emits no helper call — but the runtime module was already included and placed, so it used to ship as a dead chunk plus bare imports (#9374, #7233).

`sweep_unused_runtime_module` (in `runtime_module_sweep.rs`) closes that gap. In `finalize_chunk_plan()`, it runs after order lowering and namespace/external finalization, before deriving entry-signature exports and final cross-chunk links. It re-derives runtime demand from the same post-walk-back facts the module finalizer renders from, through four source-module channels: per-module `depended_runtime_helper` flags (with `ReExport` discounted unless some included `export * from './normal'` importee still has `has_dynamic_exports` — the exact condition the finalizer checks; CommonJS importees always keep it), the namespace-object channel gated on `namespace_included` (sharing `LinkingMetadata::ns_star_external_re_export_emitted` with the finalizer so the prediction cannot diverge from the emission), runtime-owned symbols referenced by included statements, and `referenced_symbols_by_entry_point_chunk`. If `OrderWrapState` reports synthetic runtime-helper demand, the sweep is skipped conservatively because that demand does not live in link-stage metadata. `inlineChunks` registers its `__share`/`__share_require`/`__share_export` demand through that same channel, but only after the sweep, inside the cross-chunk link step (`select_inline_common_chunks`); it never needs to keep the runtime alive itself, because every candidate's members already demand `__esmMin`/`__esm` (order-wrapped) or `__commonJS` (CommonJS), so the runtime survives the sweep whenever a record can be selected.

The sweep is **all-or-nothing and conservative**: any remaining demand — or any bail-out condition (runtime not included, runtime has side effects as in dev/HMR mode or a plugin transform) — leaves everything as decided at link time. Even with `treeshake: false`, an unmodified runtime module is included strictly on demand (`handle_include_module`), so sweeping it when zero helpers remain demanded is safe. Only a runtime with zero demand is un-included: its statement/module inclusion is cleared, its symbols are purged from `used_symbol_refs` via `remove_owned_by`, it is removed from its chunk, and a now-empty chunk is tombstoned with `PostChunkOptimizationOperation::Removed`.

**Liveness invariants the sweep relies on.** Stale references to runtime symbols survive the sweep by design — namespace statements that will not render keep their `__exportAll` reference, and chunk-level `depended_runtime_helper` bits keep their flags. All of these are filtered against `used_symbol_refs` before becoming imports or exports, so purging the runtime's symbols is what actually severs every cross-chunk edge. Every bare-import emitter tolerates `module_to_chunk == None`, and naming/rendering already skip tombstoned chunks (the same lifecycle the chunk optimizer's removals use). If the sweep removes the runtime after the provisional execution-order assignment, `finalize_chunk_plan()` re-derives chunk `exec_order`s and then rebuilds the live sorted-chunk list. Re-sorting the existing values is not enough when the runtime merely co-hosted a still-live `Common` chunk: a `Common` chunk keys on `modules[0]`, which the runtime occupied, so that chunk would otherwise keep an `exec_order` derived from the module it just lost and sort ahead of chunks it should follow. An entry chunk skips the runtime module in its key, so losing the runtime does not move it. The sweep remains the **last writer** of `used_symbol_refs`: `generate()` seals the builder immediately after `finalize_chunk_plan()` returns.

**Regression coverage:** `crates/rolldown/tests/rolldown/issues/9374/` (snapshot-asserted: no runtime chunk for a multi-entry star-to-external chain, `minify: false` so vestigial namespace declarations would also surface); issues `6992`, `7115`, `7233`, `7233_chain` cover the same class under `preserveModules` for both ESM and CJS output; `crates/rolldown/tests/rolldown/topics/runtime/sweep_shared_chunk_exec_order/` pins the exec-order re-derivation above (the order of the two imports emitted at the top of `entry_a.js` in `artifacts.snap` is the whole assertion — swapping them means the regression is back).

**Why this shape**

Runtime used to be placed by normal bitset grouping and later peeled out when a cycle was detected. That made every optimizer responsible for understanding runtime-host edge cases. Standalone-first flips the default: the initial layout is always cycle-safe, and runtime-specific processing is confined to three final passes — the optional merge into a proven host after chunk optimization, the re-placement and sole-consumer fold, then the unused-runtime sweep once the entry-level-external walk-back has settled what the finalizer will actually emit.

**Regression coverage**

- `crates/rolldown/tests/rolldown/issues/9401/` — `avoidRedundantChunkLoads` must not move the runtime into a user entry and create a helper cycle.
- `crates/rolldown/tests/rolldown/issues/8989/` — facade elimination introduces helper consumers; runtime may merge only into a downstream dominator.
- `crates/rolldown/tests/rolldown/issues/8920_2/` — fuzz-discovered shape where consumer-count heuristics produced a cycle.
- `crates/rolldown/tests/rolldown/code_splitting/runtime_host_dominator_tree_shaken_entry_import/` — `c.js` and `logger.js` import the entry `consumer.js` only for a binding that tree shaking removes; the dominator search must not follow these imports, or entry `a` loads the external import of `consumer.js` for helpers.
- `crates/rolldown/tests/rolldown/issues/9597/` — a static + dynamic import cycle that previously placed the runtime chunk inside the cycle, throwing `__exportAll is not a function`; standalone-first keeps the runtime out of the cycle.
- `packages/rolldown/tests/behaviors/runtime-host-loading.test.ts` compares source execution with bundled output on seeded graphs. It checks effects, export values, live bindings, and namespace identity with each entry loaded alone and with forward/reverse entry sequences. The cases vary dynamic-import chains and cycles, re-export facades, multiple importers, CommonJS, top-level await, strict order, minification, manual groups, emitted/duplicate entries, and `preserveModules`. Set `RUNTIME_HOST_FUZZ_SEEDS` to increase the default 18 seeds.

These fixtures assert structural invariants in `_test.mjs`, so runtime-placement regressions fail immediately rather than only showing up as snapshot drift.

## Chunk Import Order

A chunk loads its importee chunks with `import` statements (ESM) or `require()` calls (CJS) at the top of the chunk. These run before the body of the chunk, in the order in which they appear. `commit_cross_chunk_links` sets this order in `imports_from_other_chunks` and `cross_chunk_imports`. Both lists get the same order, because `inline_common_chunks` builds its import order from `cross_chunk_imports`.

When `strictExecutionOrder` is off, `sort_chunk_importees` sets the order in three steps.

1. It sorts the importees by chunk `exec_order`.
2. It puts the importees that `chunk_import_ranks` ranks in rank order, in the positions that they already have.
3. It moves each redundant direct import of a re-exported binding’s declaring chunk (the owner) toward its barrel, stopping before any unranked import that must stay in place.

The first step alone is not sufficient. `exec_order` comes from one depth-first walk over all entries (`sort_modules`). A module that an earlier entry imports gets an early `exec_order`, even when this chunk imports it after other modules. In `code_splitting/chunk_import_source_order`, entry `a` imports `read.js` first. Entry `b` imports `init.js` before `read.js`, and `init.js` sets a global that `read.js` reads. With the first step alone, `b` imports the `read.js` chunk first.

Runtime placement relies on this sort. When the runtime leaves a chunk, that chunk loses the `exec_order` 0 of the runtime module. An entry that imported that chunk first only because of the runtime then needs the second step to keep the order of its imports.

`chunk_import_ranks` walks the static imports depth-first, in source order. The walk starts at the module that leads the chunk. For an entry chunk, that is the entry module; the other modules of the chunk come last, for a module that the entry module does not reach. For a common chunk, that is the module that runs last. When one module leads a common chunk, every other module of the chunk runs because the lead module imports it, directly or indirectly, so the lead module runs last. This holds also for an import cycle: in `code_splitting/chunk_import_order_common_chunk_cycle`, `m0.js` and `m2.js` import each other, the chunk enters the cycle through `m0.js`, and `m0.js` runs last. This lead module is not the module that `assign_chunk_exec_orders` keys the chunk `exec_order` on; that is `modules[0]`, the module that runs first. The code of the lead module defines the order of its imports. This is the rule of Rollup (`getStaticDependencies` walks the modules of a chunk from the last to the first and their dependencies in source order).

When the module that runs last does not reach every other module of a common chunk, several modules lead the chunk. `chunk_import_ranks` then returns no ranks, and the chunk keeps the `exec_order` sort. The code of the lead modules does not say which of their imports comes first. The entries do: `exec_order` has the order in which the entries first reached those imports. In `code_splitting/chunk_import_order_common_chunk_interleaving`, the common chunk of `m1.js` and `m2.js` imports the chunks of `x.js` and `y.js`. Entry `a` imports `y.js` before `m1.js` and `m2.js`, so `y.js` has the earlier `exec_order`, and entry `b` needs `y.js` first. Rollup sorts the lead modules by execution order instead (`m1.js` before `m2.js`), which puts `x.js` first. Rollup gets this case right only because it folds `m1.js` and `m2.js` into the code-less entry chunk `a.js`. With `manualChunks` that force the layout of Rolldown, Rollup 4.64.0 imports `x.js` before `y.js`, and `b` reads `unset`.

The walk follows only the imports that tree shaking keeps (`push_kept_static_importees`). An import of module `M` is kept when the imported module is in the `load_dependencies` of `M`: a module that declares a binding that `M` uses, or a module with side effects. The output does not have the other imports, so they must not change the order. In `code_splitting/chunk_import_source_order_tree_shaken_import`, `dead.js` imports `data.js` only for a function that tree shaking removes. If the walk followed that import, entry `a` would import the chunk of `data.js` and `read.js` before the chunk of `init.js`, and `read.js` would read the global before `init.js` sets it. `load_dependencies` also keeps static edges for chunk placement into configured entries, plugin-emitted entries, and dynamic entries whose included statements only import or re-export (`placement_entries`). A module that is both a configured or emitted entry and a dynamic import target follows the configured or emitted entry rule. For side-effect-free entries, the walk follows such an import only when `M` uses a binding of that entry module (`referenced_symbol_owners`).

An import that is not kept can still get bindings that other modules declare, for example through a re-export module that tree shaking removes. Such an import leads to the modules that declare those bindings (the canonical owners of its named imports), because the output imports the bindings from there. In `code_splitting/chunk_import_source_order_barrel`, entry `b` imports `value` through the `barrel` package, which has no side effects, so the chunk of `read.js` takes the position of that import. The walk stops at a module of another chunk and gives that chunk the next rank. That chunk orders its own imports.

An importee that the walk does not reach keeps its `exec_order` position, except an owner that the third step moves (see below). Examples are the runtime chunk, which a chunk imports for helpers, and the imports that chunk merging adds. Thus the second step moves only the chunks that the source code of the chunk imports. The walk also does not reach every module that the chunk gets bindings from. Examples are a binding that the chunk reads through a namespace import (`ns.x`) or an `export *` of a re-export module that tree shaking removes, and a binding that a kept module re-exports but does not use. Such a chunk also keeps its `exec_order` position. A chunk that hosts the runtime module would take `exec_order` 0 and move before such an importee, so `try_merge_runtime_chunk` rejects a host that changes the evaluation order (see [Runtime module placement](#runtime-module-placement)).

A kept barrel can load the owner even when the importer also loads it directly for a binding or an inlined constant. The walk stops at the barrel, so the direct import can keep an early `exec_order` and run before an import that precedes the barrel (#12162). In the variant of `code_splitting/chunk_import_source_order_barrel` with tree shaking off, `b.js` must load `init.js` before `read.js`. Placing the direct import of `read.js` after the barrel lets the barrel evaluate its own dependencies in order. A barrel can have several owners and can run other dependencies before any of them.

`barrel_owners` considers each unranked owner separately. It chooses the earliest ranked barrel for that owner, then checks the emitted static imports, including edges from chunk merging. A later barrel cannot substitute for an earlier barrel that re-exports the binding without loading the owner. If the barrel comes first, there is no earlier source import to protect.

A [folded constant](../inline-const/design.md#side-effects-of-the-declaring-module) or a path hidden by tree shaking can need an owner earlier. Even a side-effect import can reach a barrel whose `export *` goes through a removed forwarder. In `reexport-import-order.test.ts`, the source of `early` reaches `owner` through `pure`, but the emitted chunk of `early` no longer loads `owner`. Moving the direct import past `early` would run its effect too soon.

`remove_hidden_owners` walks static source imports in rank order up to the last candidate barrel. It checks removed and deferred paths first because they have no reliable rank. When a source path reaches a candidate owner before its barrel, the check follows the emitted chunk imports from the ranked roots seen so far, including edges from chunk merging. If they still load the owner, the direct import can move and let an earlier setup module run first. Otherwise it must stay in place. Both walks share visited sets across roots, so each module and chunk is visited at most once per importer. This check only orders existing imports and never restores a binding that tree shaking removed.

Owners that can reach a static chunk cycle keep their order. In `reexport-import-order.test.ts`, grouping `first` with `pre` can make the read run before setup, even when the barrel and the owner are outside the cycle. Two paths to an already visited dependency do not form a cycle unless the second path reaches a chunk still on the current path.

`move_barrel_owners` scans the sorted imports backwards to find each barrel and the nearest stationary unranked import. Even a leaf with no imports or global references can throw during initialization, for example by reading a local binding before its declaration. The owner must run before that error. With an unranked leaf, `[owner, init, leaf, barrel]` becomes `[init, owner, leaf, barrel]`. Without the leaf, the owner can move just after the barrel. A forward pass writes owners that share a destination in their original relative order.

The strict path normally keeps the `exec_order` sort. Its order analysis models chunk evaluation with that order (see the sole-consumer fold above), and the order plan wraps the modules whose order matters.

An outside static import of a side-effectful preserved cycle member loads its facade before later imports run. Waiting for the importer's own `init_*` call can let a later import observe missing side effects. The cycle wrappers themselves import only the declarations and call each other from their bodies. The facade and its wrapper receive consecutive source ranks even with `strictExecutionOrder` because loading a facade immediately runs the module. For example, if an entry imports `a` then `b` and both require each other, DFS assigns `b` the earlier `exec_order` but `a` must run first (fixture `misc/preserve_modules/cjs_require_cycle`).

A wrapped importer can call `require_x()` and then `init_observer()` in source order. If the observer also calls its own initializer when its file loads, it runs too early. `include_preserved_wrapper_imports` follows eager static imports from the split wrappers and separates the public calls of their live, synchronous wrapped dependencies too. This keeps both calls under the importer's control even if `x` belongs to another cycle. Each wrapper enters the worklist once. The walk skips deferred imports and leaves multi-file cycles to component selection. A self-import needs no facade on its own but must still wait for earlier dependencies when a split wrapper imports it.

A multi-file source cycle keeps its public import positions even when tree shaking removes one side of a lazy require. Otherwise an entry importing `x`, `y`, then the surviving module can inherit another entry's `y`, `x` order under strict execution. Only the surviving members need to support splitting. An eliminated ESM member has no live initializer and cannot block a surviving observer.

The same importer can enter another cycle through a direct import, a wrapper or a re-export barrel. Changing which path loads first can expose an uninitialized binding. On the strict path, `strict_cycle_paths` follows the emitted static imports and shares the results across importers. The walk stops at the preserved cycle wrappers because loading their declarations in either order is safe. This also keeps an observer that requires one of those wrappers at its source position.

After the source sort, `sort_chunk_importees` puts the paths that reach a cycle back in `exec_order` within their own positions. This includes unranked imports such as the direct binding import that bypasses a barrel (fixture `misc/preserve_modules/lazy_cjs_cycle`). The facade and independent imports keep their source positions, even when another entry loads them in reverse order.

The external imports of a chunk (`direct_imports_from_external_modules`, with the externals of entry-level `export *`, `entry_level_external_module_idx`) get the first two steps on both paths, with the `exec_order` of the external modules and the ranks that `chunk_import_ranks` gives each external module that the same walk reaches. The order analysis of the strict path does not model external imports, so their order does not affect it. In `function/external/import_source_order_multiple_entries`, entry `a` imports `side-a` before `side-b`, so `side-a` has the earlier `exec_order`. Entry `b` imports `side-b` first, and its chunk must keep that order. In `function/external/import_source_order_through_internal_module`, entry `b` imports `side-b` through `mid.js`, a module of the same chunk. In `function/external/import_source_order_group_takes_entry`, a group with `includeDependenciesRecursively: false` takes the entry module `b.js` and leaves `dep1.js` and `dep2.js` in the entry chunk. The walk stops at `b.js`, which is in the group chunk, and then ranks the externals of the other modules of the entry chunk in their order. The walk does not follow the imports of the runtime module. Its helper imports, such as `node:module`, keep their `exec_order` position, as the runtime chunk does (`issues/4289`).

The chunk renders its chunk imports and its candidate external imports in the order of `Chunk::static_imports`. The walk ranks the chunks and the external modules in one sequence, and `interleave_static_imports` merges the two sorted lists by those ranks, as Rollup writes the dependencies of a chunk in the order of `getStaticDependencies`. Each list keeps its own order, so the strict path writes its chunk imports in `exec_order`. An importee without a rank goes right after the importee before it in its list, so the runtime chunk, which keeps the first place among the chunk imports, stays first. In `function/external/import_source_order_with_chunk_imports`, `index.js` imports `polyfill` before `./app.js`, and `app.js` imports `lib` before `polyfill`. With the chunk imports written first, `index.js` would load `app.js` first, and `lib` would run before `polyfill`. In CJS, an external module can need `__toESM` from a chunk that the list requires after it, so the renderer writes the conversions of the external modules after all the `require()` calls (`function/external/import_source_order_cjs_runtime_host`). `export * from 'ext'` keeps its source position in `chunk.imports`, as in Rollup, although the chunk renders it after the imports (`function/external_chunk_imports`, `output/static-imports-metadata/external-star` in the Node tests). When inline common chunks rewire the imports of a file, the importees of a record take the place of the record in that list.

`chunk.imports` keeps the relative order of the emitted dependencies in `Chunk::static_imports`. Externals emitted by a module body or from an indirect CommonJS binding that were absent from the list follow in module execution order.

In the default mode, imported chunks and external modules evaluate before the chunk body, even when the source would evaluate a module inside that chunk first. See [Automatic Code Splitting](../../docs/in-depth/automatic-code-splitting.md).

## Lazy Module Initialization Order

`ensure_lazy_module_initialization_order()` runs after chunk creation as a post-processing step on the `ChunkGraph`. It fixes a correctness issue with lazy evaluation of wrapped modules.

### The Problem

With `strict_execution_order` disabled, CJS modules wrapped in `__commonJSMin()` run on the first call to `require_xxx()`. Wrapped ESM modules initialize through an `init_*()` call. Unwrapped ESM modules execute at their position in the bundle.

During scope hoisting, each `require_xxx()` init call is placed at the point where the CJS module is first referenced. This default placement can produce incorrect initialization order when unwrapped ESM modules reference different wrapped CJS modules that have a dependency between them.

The root cause is how modules are laid out in the bundle. The link stage's `sort_modules()` (in `sort_modules.rs`) computes a global execution order via DFS of the import graph — in that analysis, `require()` is treated as an implicit static import so that required modules are ordered before their requirers. Modules are then emitted in this order. For **wrapped** modules (CJS/ESM), only the wrapper definition is placed at that position; the actual init call (`require_xxx()`) is placed wherever the module is first referenced by an **unwrapped** module. When two wrapped modules are referenced by different unwrapped modules, the init calls can end up in the wrong relative order.

Note: `sort_modules()` and `js_import_order()` (described below) are two different DFS analyses with different traversal rules. `sort_modules()` follows both `import` and `require()` edges to determine global execution order. `js_import_order()` only follows `import` edges because it specifically analyzes **eager** initialization — `require()` calls produce lazy wrappers that don't contribute to eager init order.

Consider this example (based on [#5531](https://github.com/rolldown/rolldown/issues/5531)):

```js
// leaflet.js (CJS → wrapped)
global.L = exports;
exports.foo = 'foo';

// leaflet-toolbar.js (CJS → wrapped, reads global.L)
global.bar = global.L.foo;

// lib.js (ESM → unwrapped, uses require internally)
require('./leaflet-toolbar.js');

// main.js (ESM → unwrapped)
import './leaflet.js';
import './lib.js';
assert.equal(bar, 'foo');
```

`sort_modules()` DFS from `main.js` produces: `leaflet(1) < leaflet-toolbar(2) < lib(3) < main(4)`. The execution order correctly puts `leaflet` before `leaflet-toolbar`. But in the bundled output, since both are **wrapped**, their wrapper definitions are just inert function declarations — what matters is where the init calls land:

- `lib.js` (exec_order 3, unwrapped) references `leaflet-toolbar` via `require()` → `require_leaflet_toolbar()` is placed here
- `main.js` (exec_order 4, unwrapped) references `leaflet` via `import` → `require_leaflet()` is placed here

Since `lib.js` appears before `main.js` in the bundle, `require_leaflet_toolbar()` runs first — but it needs `global.L` which `require_leaflet()` hasn't set yet:

```js
// ❌ Wrong output: require_leaflet_toolbar() runs before require_leaflet()
// lib.js
require_leaflet_toolbar(); // 💥 global.L is undefined here
// main.js
var import_leaflet = require_leaflet(); // too late — toolbar already failed
assert.equal(bar, 'foo');
```

Note: if `main.js` imported `leaflet-toolbar.js` directly (without `lib.js` as intermediary), both init calls would land in the same module region and rolldown would order them correctly. The problem only arises when init calls are split across different unwrapped modules.

**With** this pass, `require_leaflet()` is transferred from `main.js` to before `lib.js`'s region:

```js
// ✅ Correct output: require_leaflet() runs before require_leaflet_toolbar()
// lib.js
require_leaflet(); // ← transferred here by insert_map
require_leaflet_toolbar();
// main.js
assert.equal(bar, 'foo'); // require_leaflet() removed from here by remove_map
```

The function builds `insert_map` and `remove_map` on each chunk to move init calls from their default position to the correct one. `remove_map` suppresses the init call at the original location; `insert_map` prepends it before the module that needs it.

When `strict_execution_order` **is** enabled, the order plan wraps the eager carriers that need scheduling and closes over their dependent readers/importers. The plan owns lazy-init ordering for that output, so this pass is skipped entirely.

### Algorithm

The function iterates over every chunk in the `ChunkGraph` and performs six steps:

**Step 1 — Find DFS roots.** Entry chunks use the entry module. In a common chunk, a static `ImportKind::Import` edge removes its target from the roots if the target has a lower execution order than its importer. A back edge revisits a module already on the evaluation stack, so the module that started a cycle can still be a root. Roots are sorted by execution order for deterministic traversal.

**Step 2 — Build execution order map.** Collects execution order for all modules in the chunk, plus any wrapped modules from other chunks whose symbols are imported. This cross-chunk awareness is needed because a wrapped module in another chunk still requires its init call to run before dependents in this chunk.

**Step 3 — Classify modules via DFS (`js_import_order`).** Runs iterative DFS from roots, following only `ImportKind::Import` edges (skipping `require()` and `import()` since those are inherently lazy). Each visited module is classified:

- `WrapKind::Cjs` or `WrapKind::Esm` → pushed onto a `wrapped_modules` list
- `WrapKind::None` → records how many wrapped modules appeared before it in DFS order (its "wrapped dependency count"), except for a JSON module. An unwrapped JSON module declares only data, so it needs no other module to initialize first and is never a target. A wrapped JSON module stays in `wrapped_modules`, because its data exists only after its wrapper runs.

Uses the immutable link-stage `wrap_kind()` from `LinkingMetadata`.

`generate_lazy_export` removes the wrapper of every ESM JSON module, even when a wrapped module imports it. Thus, an ESM JSON module is the only unwrapped module that a wrapped module can import. The wrapped modules before such a module in DFS order can include its importers, which must run after it. Without the skip, the pass can move an init call in front of the JSON module. Through an import cycle, that call can reach an importer's wrapper before the chunk assigns it. The bundle then throws `init_* is not a function` (#10999, `crates/rolldown/tests/rolldown/issues/10999*`).

**Step 4 — Determine modules to check.** Collects all unwrapped modules that have wrapped dependencies, plus the wrapped modules they depend on (up to the maximum dependency count). If this set is empty, no reordering is needed and the function returns early.

**Step 5 — Find first init position.** Walks chunk modules in order, scanning import records. For each module in the check set, records the first `(importer, import_record_idx)` that imports it. Tree shaking can remove the statement that declares the namespace of a CommonJS import. Such a record has no `require_*()` call to move, so the scan skips it. Stops early once all positions are found.

When the build keeps a deferral of `import defer`, the walk of Step 3 also skips the deferred records. Step 5 then takes only the start record of a wrapped module (see the helper below), and only in an importer with no wrapper. See `internal-docs/import-defer/implementation.md` ("Init order").

**Step 6 — Build transfer maps.** Sorts init positions by execution order, then iterates:

- **Wrapped module** → added to `pending_transfer`
- **Unwrapped module** → pulls matching wrapped modules from `pending_transfer` and builds:
  - `insert_map[module_idx]` → init calls to prepend before this module's output
  - `remove_map[importer_idx]` → init calls to remove from their original location

A guard prevents transferring init calls from a lower-exec-order module to a higher one, which would incorrectly reorder execution.

An importer with a wrapper runs its body when its init call runs. Through an import cycle, a module that runs before the recipient of the init can make that call (`LinkStageOutput::reachable_since`, see [module execution order](../linking/module-execution-order/implementation.md#modules-that-an-earlier-module-can-reach)). The recipient is the unwrapped module, or the site described below. The body would then read the binding of the moved init before the chunk assigns it. So such an importer keeps its init statement, and the recipient gets a copy of the bare call, such as `require_lib1();` (`copy_map`). Any other importer runs after the recipient, because the guard above checks its execution order (fixture `cjs_compat/lazy_init_in_import_cycle`).

Tree shaking can remove the start record of a CommonJS module. The source runs the module at that record, so its init call goes to the importer of the record (the site) instead, when the site has no wrapper and runs no later than the unwrapped module. The init call goes to the start of the site. The init calls of the earlier imports of the site move there too, so they still run before it. The loop handles the modules in execution order, but a `require()` can give a later import of the site a lower execution order. So the calls for a site join `insert_map` after the loop, sorted by their records in the site, after the calls that the site gets as an unwrapped module. Step 3 still follows the removed record for this reason: a later module can read the binding through a cycle. Without the site, the init runs after the body of the site, so it reads a state that the source does not see.

The site is the start record, not the first import in chunk order: an importer runs after the modules of its later imports, but it starts its first import before them. When the entry imports the CommonJS module first, a removed import in a later module is not the site. All three cases are in `crates/rolldown/tests/rolldown/issues/12222` (`order.mjs`).

Some sites cannot take the init. A site with a wrapper runs its body in its own init call. For an earlier `export *` record, the finalizer writes the init call (`init_x()`, or `__reExport(..., require_x())`) in place, so that call cannot move with the init. For these sites, the pass keeps the result that it gives without the tree-shaken filter of Step 5: when a tree-shaken record comes first in the scan, the init does not move (that record moved nothing), and otherwise the init moves to the unwrapped module (`star.mjs` in the same fixture). A site that runs after the unwrapped module is a module that the source runs the CommonJS module before, so the init moves to the unwrapped module.

### Helper: `js_import_order()`

Iterative DFS from the chunk's roots. Only follows `ImportKind::Import` edges — `require()` and `import()` are inherently lazy so they don't contribute to eager initialization order. With the deferral of `import defer` kept, it also skips the deferred records. Returns modules in DFS visit order, and the start record of each module that is not a root: the record through which the walk first reaches the module, as the native evaluation does.

### Output: `insert_map`, `remove_map` and `copy_map`

These maps are stored on each `Chunk` and consumed during module finalization (see [Transferred Finalized Imports](../ast-mutation/implementation.md#transferred-finalized-imports)):

- The finalizer of an importer removes the init statement of each record in `remove_map`, and keeps it as a fragment.
- For each record in `copy_map`, the importer keeps the init statement, and keeps the bare init call (`require_foo();` or `init_foo();`) as a fragment.
- `finalize_modules` prepends the fragments of the records in `insert_map` to each module, in list order.

```rust
// On Chunk (in rolldown_common::chunk)
pub insert_map: FxHashMap<ModuleIdx, Vec<(ModuleIdx, ImportRecordIdx)>>,
pub remove_map: FxHashMap<ModuleIdx, Vec<ImportRecordIdx>>,
pub copy_map: FxHashMap<ModuleIdx, Vec<ImportRecordIdx>>,
```

## ChunkGraph

```rust
pub struct ChunkGraph {
    pub chunk_table: ChunkTable,                    // IndexVec<ChunkIdx, Chunk>
    pub module_to_chunk: IndexVec<ModuleIdx, Option<ChunkIdx>>,
    pub entry_module_to_entry_chunk: FxHashMap<ModuleIdx, ChunkIdx>,
    pub post_chunk_optimization_operations: FxHashMap<ChunkIdx, PostChunkOptimizationOperation>,
    // ...
}
```

- `chunk_table` — All chunks, indexed by `ChunkIdx`. May contain removed chunks (marked in `post_chunk_optimization_operations`) since re-indexing would be expensive.
- `module_to_chunk` — Which chunk each module belongs to. O(1) lookup.
- `chunk_idx_to_reference_ids` stores the reference IDs from `this.emitFile({ type: 'chunk' })`.
  Each key is the index of an entry chunk.
  `create_entry_facade` moves the IDs to the index of the new facade.
  If the chunk optimizer removes a facade, the map keeps the index and IDs of that facade.

  `emitted_chunk_reference_ids_by_file` groups the IDs by the index of the output chunk.
  For a removed facade, the method finds the index in `entry_module_to_entry_chunk`.

  - When `optimize_facade_entry_chunks` removes a facade, it stores the index of the chunk that contains the entry module.
    That chunk provides the exports of the entry.
  - If `apply_common_chunk_merges` merges that chunk into another chunk, it stores the index of the destination chunk.
  - `restore_order_wrap_entry_facades` stores the index of a restored facade.

  In multi-file ESM and CommonJS output, an emitted entry whose ESM-wrapped module is merged into a manual group keeps its own facade.
  `getFileName()` returns the filename of that facade.

  The optimizer keeps the facade of an emitted entry with an explicit `fileName`.
  `getFileName()` returns that filename, so the facade must write the file.
  The facade re-exports from the group chunk, so the output has one more file than Rollup's output.
  See the `plugin/context/emit-chunk-with-filename-in-code-splitting-group` test.

  `set_emitted_chunk_preliminary_filenames` and `set_emitted_chunk_filenames` use `emitted_chunk_reference_ids_by_file`.
  The preliminary and final filenames from `getFileName()` identify the same output chunk, even when the filename pattern contains `[hash]`.
  See the `plugin/context/emit-chunk-in-code-splitting-group` test.

## Related

- [rust-bundler](../rust-bundler/implementation.md) — Build lifecycle
- `crates/rolldown/src/stages/generate_stage/mod.rs` — Generate stage entry point
- `crates/rolldown/src/stages/generate_stage/manual_code_splitting.rs` — User-defined chunk groups
- #8595 — Bug caused by bit position / chunk index mismatch when external entries exist
