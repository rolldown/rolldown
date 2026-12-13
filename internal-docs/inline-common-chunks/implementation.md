# Inline Common Chunks — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

`output.codeSplitting.inlineChunks` adds one struct, `InlineCommonChunksState` (`crates/rolldown/src/stages/generate_stage/inline_common_chunks/`), and threads it through the generate stage. Selection and placement happen inside the cross-chunk link step, on the derived final edges; the physical file graph is projected right after the links are committed; naming, module finalization and the ESM renderer treat a carried record's modules as part of the carrying file. Three runtime helpers (`__share`, `__share_require`, `__share_export`) implement the registry. A record that an `import()` in another chunk loads gets a loader: a common chunk without modules that prints the record's factories and exports nothing.

## Options

| Layer      | Where                                                                                                                                                           | What                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TypeScript | `packages/rolldown/src/options/output-options.ts` (`InlineChunksOptions`), `validator.ts`, `bindingify-output-options.ts`                                       | `{ maxSize?: number, maxDuplicatedSize?: number, exclude?: string \| RegExp \| fn \| Array }`. `exclude` functions are batched into one napi call like `groups[].test`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Binding    | `crates/rolldown_binding/src/options/binding_output_options/binding_manual_code_splitting_options.rs`                                                           | `BindingInlineCommonChunksOptions`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Common     | `crates/rolldown_common/src/inner_bundler_options/types/inline_common_chunks_options.rs`                                                                        | `InlineCommonChunksOptions` (raw, deserializable for fixtures) and `NormalizedInlineCommonChunksOptions { max_size: usize, max_duplicated_size: u64, exclude }`; `NormalizedBundlerOptions::inline_common_chunks` is `Some` exactly when `maxSize > 0`; `maxSize: 0` normalizes to `None`.                                                                                                                                                                                                                                                                                                                                                                        |
| Validation | `crates/rolldown/src/utils/prepare_build_context.rs` (`verify_inline_common_chunks_options`, and the `strictExecutionOrder` default in `prepare_build_context`) | `maxSize` must be a non-negative safe integer or positive `Infinity` (normalized to `usize::MAX`, with no size check). `maxDuplicatedSize` has the same range, defaults to 50 KiB when omitted, and normalizes to `u64::MAX` for `Infinity`, which skips the duplication check. `maxSize > 0` requires `format: 'es'`, an explicit `preserveEntrySignatures` of `false` or `'exports-only'`, and `preserveModules` and `experimental.onDemandWrapping` to be off. Validation rejects `strictExecutionOrder: false`. `prepare_build_context` then turns `strictExecutionOrder` on when the option is omitted. Errors are `InvalidOptionType::InlineCommonChunks*`. |

A fixture's `configVariants` entry with `codeSplitting: { experimentalInlineCommonChunks: { maxSize: 0 } }` snapshots the same input with the option off.

## Pipeline position

```
generate()
  ├─ prepare_inline_common_chunks()          evaluates `exclude` once (async), marks `.d.ts`
  ├─ generate_chunks()                        extracts standalone runtime chunk
  ├─ finalize_chunk_plan()                    order lowering, sweep, signature facades, sealed init facts and logical links
  ├─ used_symbol_refs.seal()
  ├─ select_inline_common_chunks()            <- selection point: records, placement, registry demand
  ├─ compute_cross_chunk_link_state()         again, only when something was selected: the demand
  │                                            adds the runtime chunk's `__share*` imports/exports
  ├─ commit_cross_chunk_links()               commits ordered logical imports and exports
  ├─ apply_inline_common_chunks_links()       <- physical projection
  ├─ plan_lazy_host_inits() and add_deferred_import_facades() where applicable
  ├─ place_runtime_module()                   keeps the registry separate when records exist
  ├─ generate_chunk_name_and_preliminary_filenames()   record id; carriers' moduleIds
  ├─ deconflict_chunk_symbols()               per file, over own + carried modules
  ├─ finalize_modules()                       own modules in place and printed; finalize_inline_copies() per carried copy
  └─ render_chunk_to_assets()                 render_inline_records() prints factories and bridges
```

## State

```rust
pub struct InlineCommonChunksState {
  excluded_modules: FxHashSet<ModuleIdx>,
  records: FxIndexMap<ChunkIdx, InlineRecord>,           // selected chunks, exec order; `id`, `loader`
  placement: InlinePlacement,                          // readers, carried, reading_files (place.rs)
  names: FxHashMap<ChunkIdx, FileInlineNames>,           // file -> exports param, file bridges, factory bridges
  runtime_chunk: Option<ChunkIdx>,
}
pub struct FileInlineNames {
  pub exports_param: CompactStr,
  pub bridges: FxHashMap<ChunkIdx, CompactStr>,                            // record -> `var share_x`
  pub factory_bridges: FxHashMap<ChunkIdx, FxHashMap<ChunkIdx, CompactStr>>, // carried record -> (record it reads -> binding)
}
pub struct InlineReader { pub file: ChunkIdx, pub reader: ChunkIdx }   // whose names, whose bridges
```

`ChunkGraph` and `Chunk` carry no record-specific fields; that state lives in `InlineCommonChunksState`. A record's `preliminary_filename` and `pre_rendered_chunk` stay empty; filename generation, in-place finalization, `detect_ineffective_dynamic_imports` and `instantiate_chunks` skip records. A loader is an ordinary file chunk to every pass; `InlineRecord::loader` and `loaded_record` connect it to its record. `resolve_file_urls` resolves a record's file URL references once for each carrier, keyed by the carrier, which is the file the copy's finalization reads them for.

## Selection (`inline_common_chunks/select.rs`)

Selection reads `CrossChunkLinkState` after order lowering, the unused-runtime sweep and liveness sealing. Every candidate already demands `__esmMin`, `__esm` or `__commonJS`, so the sweep keeps the runtime whenever a candidate exists. Selection needs a separate runtime file for the registry. [Runtime placement](../code-splitting/implementation.md#runtime-module-placement) runs later and preserves that file for any selected records. The static importee table is `index_imports_from_other_chunks` plus the edges chunk merging pre-populated on `Chunk::imports_from_other_chunks`, the same union `commit_cross_chunk_links` writes.

`prefers_inline_common_chunk` lets dynamic already-loaded reduction and common-chunk merging preserve small, eligible module groups before entry assignment; dynamic already-loaded reduction still merges such a group into a static entry that strict execution order splits anyway, when another move into that entry is still rejected (`keep_preferring_moves_into_split_entries`, see [design.md](design.md#keeping-shared-code-available-for-inlining)). It shares `inline_common_chunk_module_bailout` with final selection and ignores runtime modules, whose placement is separate. `prefers_inline_with_dynamic_entries` is the same check with the modules that only `import()` makes entries accepted: common-chunk merging uses it, and dynamic already-loaded reduction uses it to pick the moves that `keep_inlinable_dynamic_entry_atoms_shared` decides.

The rule list from `design.md` is applied to every live chunk in `sorted_chunk_idx_vec` order (`keep_as_file_reason`). Two rules need whole-graph facts: chunks declaring a symbol another chunk exports (`foreign_exported_owner_chunks`: ownership from the derivation's `symbol_chunk` table, because an order wrapper's CommonJS interop symbols are declared in the CommonJS module's chunk while the importing module owns them, and for an exported namespace alias also the chunk declaring the namespace binding, since the file prints `var x = ns.prop` for it) and chunks whose symbols a direct-`eval` module references (`eval_read_chunks`). `import.meta` is the scanner's per-statement `StmtInfoMeta::ImportMeta` flag, checked only on included statements; the scanner does not set it for `import.meta.ROLLDOWN_FILE_URL_*`, nor in dev mode for exactly the `import.meta.hot` expressions `rewrite_import_meta_hot` rewrites, and selection allows the `ImportKind::HotAccept` records that only dev mode creates, whose specifiers `rewrite_hot_accept_deps` prints as module ids; an emitted asset is a module the file emitter associates with a file reference (`file_ref_for_module`), as the builtin asset and copy module types do; a star re-export of an external is `star_exports_from_external_modules`, for which the finalizer prints an import declaration inside the module body. After the per-chunk rules, a Tarjan SCC over the static chunk graph (runtime chunk excluded) drops every candidate that shares a component with a non-candidate, and keeps the components of more than one candidate for the duplication check (`keep_mixed_cycle_members_as_files`). The placement loop then drops a record no file other than its own loader carries and a record that a file holding a direct-`eval` module would print (`eval_files`), recomputing the placement until every record passes: a carrier names its own modules and its records' in one pass, and a binding an `eval` reads by its source name must not be renamed. When neither drops anything and `maxDuplicatedSize` is finite, the loop drops the records over the duplication limit (`over_duplicated_records`, rule in `records_over_duplication_limit`; see [design.md](design.md#why-each-candidate-rule-exists)) and recomputes the placement.

A dynamic target stays a file unless it is a dynamic entry host (`dynamic_entry_hosts`): a common chunk that every module naming it in `entry_module_to_entry_chunk` names as a dynamic entry placed in it, with its namespace in `common_chunk_exported_facade_chunk_namespace`. Those modules pass the "hosts an entry module" rule for that chunk; every other entry module, and every entry module in `prefers_inline_common_chunk`, fails it. In the placement loop each record that a live chunk's `index_cross_chunk_dynamic_imports` names gets a loader index, `chunk_table.len()` plus its position among them in record order, and the placement is computed with these loaders. A loader the placement leaves without a carried record is dropped and the placement recomputed; the dropped set starts empty again after every rejection. After the loop `add_loader_chunks` creates them at those indices, each right after its record in `sorted_chunk_idx_vec`.

Selecting registers the registry demand on the reading files: `ShareRequire` for every file that reads a record, plus `Share` and `ShareExport` when it carries one. A loader that carries something gets `Share` and `ShareExport`, and `ShareRequire` when a factory it prints reads a record; a chunk with an `import()` of a record gets `ShareRequire`. Records register nothing: their modules' own helper demand (`__esmMin`, `__commonJS`) is on the record chunk's synthetic statements and is taken over by the carriers in the projection. `compute_runtime_symbol_closure` then pulls `__share_factories`, `__share_records`, `__create` and `__defProp` in. `generate()` derives the link state once more so the runtime chunk exports the helpers and the reading files import them; the placement computed from the second derivation's non-runtime edges must equal the first (asserted in the projection).

Every decision is logged: `RD_LOG=rolldown::inline_common_chunks=debug` prints `kept as file` with the rule, `selected as record` with size and readers, and each carrier's takeover.

### Deferred imports

For a static `import defer`, every reader obtains the same initializer and live bindings from the record. An eager import calls that initializer in its order wrapper. A deferred read calls it at the access. For a call such as `ns.f()`, `try_rewrite_bridge_member_callee` leaves the original node for `wrap_deferred_access` so the initializer runs before the function and the bridge never becomes its receiver.

`inline_common_chunk_module_bailout` keeps a target marked `dynamic_defer_target` in a file even when an eager entry also imports it. [`import.defer()`](../import-defer/implementation.md) reads the deferred namespace from the imported file's exports. A record loader only registers factories.

## Placement (`inline_common_chunks/place.rs`)

`compute_placement` reads static and dynamic importee tables, liveness, independent entry points and chunk execution order. `readers[c]` lists the records among `c`'s static importees in execution order. Each file needs the depth-first post-order closure of those records. A Tarjan traversal of the projected static graph removes factories that dependencies outside its static cycle already register; `registered[f]` contains the registrations guaranteed when that file's code runs.

`prune_async_inherited_records` derives the dynamic edges of each file and every record it can print after that static pass. Its work queue begins at user-defined entry chunks and the output chunks in `emitted_chunk_reference_ids_by_file()`, each with an empty bitset. This includes common chunks that replaced plugin-emitted facades. A static edge propagates the source's incoming bitset. A dynamic edge also adds its `registered` set. The first path discovers a file and each later path intersects its bitset. A changed set requeues that file. The final incoming bitsets remove redundant factories from `carried`. This graph includes all resolved internal dynamic parents even if some copies are then omitted. The [supported loading paths](./design.md#supported-loading-paths) define which runtime loads can rely on these registrations.

`reading_files` lists every file with a non-empty `readers` entry; a file carrying no factory still gets bridges, `__share_require` and the runtime import. A record with no carrier is dropped by selection. The [design](./design.md#registration-on-entry-loading-paths) explains the ordering proof.

`loaders` maps a record to its loader. A loader needs its record's closure like a file that imports only the record, has no `readers` entry (it prints no bridge of its own), its projected static importees are the record's expansion, and a dynamic edge into the record goes into the loader. At selection the loaders have no row in the edge tables yet; they are never entries.

## Physical projection (`inline_common_chunks/rewire.rs`)

Right after `commit_cross_chunk_links` wrote `imports_from_other_chunks` and `cross_chunk_imports`:

- Every chunk's `cross_chunk_dynamic_imports` names a record's loader instead of the record, and drops a record without a loader.
- `readers`/`carried` are recomputed from the committed edges and must equal the selection-time placement, which the runtime demands were registered from (asserted).
- A record drops its imports of other records and keeps the rest.
- A file that reads or carries records (`inline_files`, loaders included) keeps its committed import order and expands every record in place into the record's own committed importees (recursively for records a record reads, each once): the files behind a record, externals included, evaluate where they did before projection. The import items are the file's own plus those of every record it carries, per importee; a record the file reads without carrying it expands into bare imports. The runtime chunk is imported first.
- A file takes over the `cross_chunk_dynamic_imports` of the records it prints, deduplicated with its own. Cross-chunk linking excludes imports in removed statements and records marked `DeadDynamicImport`. The finalizer rewrites each resolved internal target relative to that file.
- Afterwards no live file has an edge to a record (asserted).

The projection leaves `exports_to_other_chunks` as committed: a record's export names are the getter keys of its exports object, and consumers resolve them like any cross-chunk export name.

## Naming

In `generate_chunk_name_and_preliminary_filenames` a record gets the `[name]` any common chunk would get (its last module's representative name; the `sanitizeFileName` hook does not run for it), its loader gets the same name through the hook, as a file, and its registry id (`InlineRecord::id`, `record_id`) is that name plus eight characters of the xxhash of its members' stable ids, sorted: `shared-ZmCA4nrZ`. The id is fixed before anything is rendered and printed as it is; it identifies the record within its build and stays the same across builds while the module set does, so a carrier's hash, which covers the copies it prints, moves only with the carrier's own content. Two records of one build whose name and eight characters collide rehash until they differ. The id carries no content hash: files of two builds that meet in one page and import the same runtime file share a registry, and the option does not support that (design.md, principle 10 and the unresolved questions).

## Deconflicting

A file that reads or carries records is deconflicted once, by the ordinary `deconflict_chunk_symbols`, over an `InlineNamingInput` (`inline_common_chunks/naming.rs`): its own modules and every carried record's modules merged in ascending execution order, and the synthetic statements (`init_*` declarations) of its own chunk and of the carried records. The records' top-level symbols therefore get names in the carrier's table exactly like the carrier's own; that is more conservative than the factory scope requires, and either side can get a `$1` suffix it would not have as separate files: a record symbol when the carrier declares the name first, a carrier symbol when a record module that executes later claims it. A function's or class's `.name` can therefore differ from the option-off build, in the record's modules and in the carrier's own (design.md, unresolved questions). The same renamer then names, avoiding the nested-scope bindings of all those modules, one file-level bridge per record the file reads (`share_<name>`), one factory-local bridge per record each carried factory reads, and the factories' `exports` parameter (moved aside when any module in the file reads a global `exports`).

Because the carrier's import table already holds the carried records' import items (projection), one import declaration per importee covers the file and its factories, and a symbol both need is one binding.

## Consumer references (module finalizer)

`ScopeHoistingFinalizerContext` carries `file_idx` (the file the code is printed in, whose `canonical_names` the finalizer reads through `chunk`) separately from `chunk_idx` (the chunk the module is placed in); together they form the `InlineReader` a bridge lookup needs. `InlineCommonChunksState::bridge_read(reader, canonical_ref, ..)` answers `Some((bridge, export_name))` when the symbol's chunk (`symbol_db.get(ref).chunk_idx`, committed by the link pass) is a record other than `reader`, using the file's bridges for a file and the factory's bridges for a record printed in it; `ScopeHoistingFinalizer::inline_bridge_member` and `GenerateContext::inline_bridge_pattern` both go through it. Hooks:

- `finalized_expr_for_symbol_ref` renders `bridge.export_name` and, when the expression is a callee, `(0, bridge.export_name)`. A call the finalizer marks pure gets the same guard. The [CommonJS named import optimization](../linking/commonjs-import-calls/implementation.md) leaves bridge guards in place. The wrapper calls the finalizer prints itself (`init_x()`, `require_x()`) stay bare because the `__esm`/`__commonJS` wrappers never read `this`.
- `try_rewrite_member_callee` also handles a member callee that resolves to exactly a bridge member (`ns.f()`), the callee of an optional call inside a `ChainExpression` (`f?.()`, `ns.f?.()`), a tagged-template tag, and in each of these positions a parenthesized optional member (`(ns?.f)()`, `(ns?.f)?.()`, `` (ns?.f)`x` ``). For bridge members other than module wrappers, `callee_guard.rs` fails the build on any of these forms left bare after finalization.
- `wrapper_is_reachable_in_chunk` distinguishes logical chunk ownership (`chunk_idx`) from physical carrier file membership (`file_idx`): a carrier's `canonical_names` holds the names of every record it carries plus the file's own declarations and imports, so `canonical_names` alone cannot establish cross-record or carried-record reachability. A wrapper owned by another record is reachable only through a bridge (`inline_bridge_member`, so `init_*()` calls into a record are emitted as `bridge.init_x()`), and a wrapper owned by a plain file is reachable from a carried record only if that record's own `imports_from_other_chunks` imports it.
- A write to a property of a CommonJS default import (`lib.count = 1`, `lib['k'] = v`, `delete lib.count`) or a [call of one](../linking/commonjs-import-calls/implementation.md#calls-through-a-default-import) (`lib.inc()`) keeps `.default`, which the link stage decides. Its object goes through `finalized_expr_for_symbol_ref` too, so `ns` in `ns.default.count` is the bridge member when a record owns the namespace binding.
- `canonical_name_for` asserts in every build that a symbol owned by a record is never printed by name from another chunk: a carrier's name table holds the record's names too, so a reference that skipped the bridge would name a binding that exists only inside the factory, or a same-named binding of the carrier.
- `GenerateContext::finalized_string_pattern_for_symbol_ref` (entry prologues, the getter table) takes the same path, with the file as `chunk_idx` and the reader as its `cur_chunk_idx` argument.
- `try_rewrite_import_expression` points an `import()` of a record's dynamic entry module at the record's loader, relative to the file the code is printed in; an `import()` inside the record itself keeps the same-chunk `Promise.resolve().then(...)` form. `rewrite_dynamic_import_for_merged_entry` then gives the `.then` callback the registered copy first: `(n = __share_require(id), n.init(), n.namespace)`, with the record's export names. For a record without a loader the promise is `Promise.resolve()`.

`finalize_modules` skips a record's modules in the in-place pass. `finalize_inline_copies` (`inline_common_chunks/finalize.rs`) then finalizes them once per carrier: for each carrier, for each carried record, for each module, `EcmaAst::clone_with_another_arena` (semantic ids preserved), a finalizer context with the carrier's `canonical_names` and `InlineReader { file: carrier, reader: record }`, and `render_normal_module` with one level of indentation. The results (`CarriedRender { record, modules: Vec<ModuleRenderOutput> }`) are kept per carrier until the files are instantiated. Errors from every carrier's copy, the declaration check's and the callee guard's included, fail the build; the finalizer's warnings are taken from a record's first carrier only. A module whose finalized body still holds an import or export declaration (a shape no selection rule caught) fails the build with an error naming the module, instead of printing a syntax error into the carrier. `render_chunk_exports` asserts in every build that a file exports no symbol a record declares.

## Rendering

`instantiate_chunks` hands each file its `CarriedRender`s. `EcmaGenerator` turns them into `RenderedModuleSource`s through the same `render_ecma_module` as the file's own modules (source maps, module markers), adds them to `RenderedChunk.modules`, and `render_esm` prints, after the file's imports and before anything else (`share_factory.rs::render_inline_records`):

```js
import { i as __share_require, n as __share, r as __share_export, t as __esmMin } from "./rolldown-runtime.js";
__share("shared-ZmCA4nrZ", ((exports) => {
	// shared.js
	var count;
	function init_shared() { ... }
	__share_export(exports, {
		n: () => count,
		r: () => init_shared
	});
}));
var share_shared = __share_require("shared-ZmCA4nrZ");
// a.js
function init_a() {
	return (init_a = __esmMin((() => {
		share_shared.r();
		globalThis.events.push("A " + share_shared.n);
	})))();
}
init_a();
```

The factory is parenthesized when `optimization.pifeForModuleWrappers` is on (the default outside the neutral platform), as rolldown's `__esmMin` wrappers are: the engine then compiles it while it compiles the file, off the main thread when the file is streamed, instead of at the factory's first `__share_require` on the main thread. oxc's parser keeps the parentheses as the function's `pife` flag, so the minifier prints them again.

Factories come in `carried` order (dependencies first); a factory that reads other records opens with `var share_y = __share_require("<id>")` for each. `RenderedChunk.imports` comes from the projected `cross_chunk_imports`; content hashes include the factory text and the record ids; the runtime import carries its placeholder. `renderChunk`, `renderBundle`, `augmentChunkHash` and `generateBundle` see only files, and each carrier lists the carried modules after its own in `moduleIds` and in execution order in `modules`: a record's module belongs to every file that prints it.

In dev mode (`experimental.devMode`) each factory also registers the graph rows of the record's modules, right after its bridges (`render_register_graph_source`). See [design.md](./design.md#dev-mode).

Native Rust `renderBundle` hooks receive each file's `originate_from` logical chunk index and immutable chunk/module table borrows. The import-map plugin keys the first common chunk of a given name by that name and later chunks by the minimum `(is_path, path, id)` key in their original logical membership. Filesystem IDs are relative to `cwd`, and `path` strips the package install path as described in the [chunk hash implementation](../chunk-hash/implementation.md#chunk-import-map). Non-path IDs retain their original strings. Entry keys use the facade module. Copied factories appear in the complete printed-module metadata but do not enter that calculation. The origin index is only a lookup key for the current generation.

## Runtime registry

In `crates/rolldown/src/runtime/runtime-base.js`; flags regenerated into `crates/rolldown_common/src/generated/runtime_helper.rs` by `just update-generated-code`. See `../runtime-helpers/implementation.md` for the state machine.

## Tests

- Rust fixtures: `crates/rolldown/tests/rolldown/function/inline_common_chunks/` pin the output shape (`basic`, `dynamic_import_member`, `record_reads_record`, `cycle_in_record_from_x`, `cjs_member`, `call_forms`, `dynamic_entry_reader`, `record_imports_file`, `carrier_shadows_record_global`, `carrier_names_collide`, `two_records_share_import`, `record_reads_global_exports`, `inherited_from_dependency`, `minify`, `sourcemap`, `inherited_through_projection`, `import_meta_file_url`, carriers in two directories whose copies resolve file URL references through a `resolveFileUrl` hook and the default rendering, each entry run in its own process, `dev_mode`, an `experimental.devMode` build that checks the record's graph rows are registered before any patch and runs an HMR update through the record, and `dev_mode_hot_accept`, two records whose modules call `import.meta.hot.accept()`, one self-accepting and one accepting a dependency, each updated without a full reload; `import_target`, `import_target_reads_record`, `import_target_from_record` and `import_target_cjs`, records an `import()` loads through a loader, and `import_target_registered`, whose only `import()` runs where the record is registered and loads nothing), the `kept_as_file/*` shapes (an entry's implementation chunk, a chunk re-exported by a dynamic entry, a static cycle with a file, a member that is an emitted asset, a dev-mode member that reads both `import.meta.hot` and `import.meta.url`, a member reading `import.meta.hot` outside dev mode, a dynamic entry host no file imports) and the `errors/*` messages (an invalid `maxSize`, a missing requirement, `strictExecutionOrder: false`). `basic`, `cjs_member`, `import_target`, `record_imports_file` and `record_reads_record` also build with `maxSize: 0` (a `configVariants` entry named `off`), so each snapshot holds the output with the option off next to the output with it on. `compute_placement` has unit tests in `place.rs`.
- Node: `packages/rolldown/tests/behaviors/inline-common-chunks/`. The suite covers unlimited size, removed `import.meta`, dynamic-loader target paths and hashes, main/lazy placement, public module loading through emitted entries and excluded dependencies, untracked relative imports in different output directories, and modules an `import()` loads while another file imports them statically. The differential cases build with the option off and on, run each configured and plugin-emitted entry as the root of a fresh Node process and compare logs, exports, identities and errors; the harness also checks local registration order and that the runtime chunk is imported first, and that a file registers nothing unless it reads a record or an `import()` loads it for a record; executed paths check factory availability through the runtime. `registry.test.ts` loads `runtime-base.js` and pins the five registry states. `inline-common-chunks-fuzz.test.ts` generates module graphs and option sets from a seed (`tests/src/inline-common-chunks/fuzz.ts` lists the shapes) and runs the same off/on comparison; `INLINE_COMMON_CHUNKS_FUZZ_SEEDS` raises the seed count.

## Invariants

- A record is never instantiated, named as a file, or listed in another chunk's `cross_chunk_imports` (asserted after projection).
- The placement computed at selection equals the one computed from the committed edges (asserted), which leaves every record with at least one carrier; a file carries the closure of the records it reads minus the registrations guaranteed by its static dependencies and entry loading paths.
- A record id follows the record's module set; a file's hash covers the copies and ids it prints, so a hashed file that keeps its name keeps its bytes.
- Every name a factory uses comes from the carrier's own renamer, and every import a factory needs is in the carrier's own import table. A record's symbol is printed by name only inside its own chunk. Every other chunk reads it through a bridge (asserted in `canonical_name_for`). Only module wrappers can be bare bridge callees or template tags. Other calls keep `this` undefined with a sequence that starts with `0` or a deferred initializer. `inline_common_chunks/callee_guard.rs` checks each finalized module and record copy against the record's wrapper symbols and fails the build on a bare call.
- Along supported loading paths, a registration precedes any `__share_require` that can see it, earlier in the same file, in a static dependency that has already run, or on every prior entry loading path; the first `__share(id)` wins; a completed, executing or failed record never re-runs its factory.

## Related

- [design.md](./design.md)
- `../code-splitting/implementation.md`
- `../runtime-helpers/implementation.md`
