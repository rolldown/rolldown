# AST Mutation Between Passes

## Summary

Rolldown threads per-AST-node metadata between compiler passes via side tables. The cross-pass identity key is now oxc's post-semantic `NodeId`, while `Span` remains source-location metadata for diagnostics, comment text, source maps, and generated replacement spans.

The public oxc type is `oxc::semantic::NodeId`. It is the implementation behind the `node_id()` / `set_node_id()` accessors on AST nodes after semantic analysis; there is not a separate public `AstNodeId` type in the version Rolldown currently uses.

## Pass Overview

Rolldown's bundling pipeline has three stages that interact with the AST:

- **Scan** - `ScanStage::scan` parses each module, runs Rolldown's pre-scan AST tweaks, then rebuilds semantic/scoping information. This final rebuild is what assigns every node — including the nodes the tweaks created — its `NodeId`, so the subsequent read-only walk via `AstScanner` sees stable ids while populating `EcmaView` side tables.
- **Link** - `LinkStage::link` performs cross-module work such as symbol binding, export resolution, tree shaking, and cross-module optimization. It still does not mutate the AST, but it can derive additional side tables from scan-time records.
- **Generate / Finalize** - `ScopeHoistingFinalizer`, driven from `GenerateStage::generate`, is the main stage that mutates the AST in place. It visits interesting nodes, calls `node_id()`, and queries the side tables to decide what to rewrite.

Between passes, Rolldown does not hold direct references to AST nodes. Lifetimes and parallel cross-module work make that impractical. The durable identity for a node within one module AST is therefore its `NodeId`.

Oxc records each comment's owner in `comment.node_id` and updates it when semantic analysis renumbers the nodes. The pre-processor, scanner and Vite dynamic import plugin each build their own `ViteIgnoreComments` index for the AST they visit. A leading `@vite-ignore` on an import or its specifier applies to that import. When Oxc strips parentheses, a comment before the opening parenthesis can be dangling on the import. Check that it precedes the specifier, since a comment after the closing parenthesis can have the same owner. Comments inside the options or a nested import belong to their own nodes. For `new URL()`, only the first argument is checked.

Type stripping and constant folding can replace the argument that owns a leading `@vite-ignore`. Before transforms, Rolldown records the original argument ID for each affected `import()` or `new URL()` call. These passes preserve the IDs of surviving calls. Before pre-processing, Rolldown uses each call's ID to transfer the directive to its current argument. Modules without leading Vite directives skip both walks.

Oxc uses the owner's `NodeId` to print comments. When the finalizer unwraps an export, lowers a class, or hoists a used binding, it records the replacement statement. After the walk it redirects comments through any chain of replacements. This keeps the inner declaration's identity intact.

When the finalizer replaces an identifier reference with a newly built expression, the outer expression inherits the reference's `NodeId`. A rewritten member access (`ns.url`, `ns?.url`, or `import.meta.url` in CommonJS output) inherits the access's `NodeId` after its replacement has been walked, so that the walk does not find the original access's record again. This keeps directives such as `import(/* @vite-ignore */ name)` attached to the specifier even when linking changes its shape.

Leading comments on removed directives and imports move to the program root. Coverage directives such as `/* c8 ignore next */` follow a replacement statement but never move to the root, where they could suppress coverage on unrelated code. Purity annotations stay with the node whose flags control their emission.

Legal comments outlive their statement. When tree shaking or linking removes a statement, its legal comments move to the next kept statement in source order, or to the program root if no earlier statement is kept. If no kept statement follows, Oxc prints them at the end of the module.

## Statement inclusion

A `StmtInfoIdx` identifies a unit of tree shaking. Index zero belongs to the module namespace. The scanner then records each top-level statement in source order, with one record per declarator for a plain or exported variable declaration. Destructuring keeps the entire binding pattern and its initializer in one record. Nested declarations belong to the enclosing statement or initializer.

`StmtInfoSource::iter` gives the scanner and link-time AST walks the same ordering. Each declarator sees its original declaration and export ancestors. The inclusion worklist follows the symbols and import records of each live initializer independently, so an unused cycle of sibling functions has no root.

`StmtInfos` records a range only for declarations with multiple declarators. Use `source_position` for a random lookup and zip `source_ranges` with the program body for sequential access. The linker can append synthetic records without a corresponding body statement. The finalizer filters each declaration in place before rewriting references, preserving the statement's leading comments and each retained node's identity and source location.

## NodeId Contract

The shared invariant across passes:

- **Insertion**: scan/link write side-table entries using the `NodeId` of the AST node being recorded.
- **Lookup**: finalizer or another later AST walker reads `node_id()` from the current node and queries the table.
- **Required guarantees**: the node comes from the same post-semantic AST, and the side table is scoped to the module unless the key also includes `ModuleIdx`.

Important constraints:

- `NodeId` is only unique within a single AST. Any table that combines records from multiple modules must key by `(ModuleIdx, NodeId)`.
- The parser and builders assign IDs, but semantic analysis may reassign them. Record IDs only after the final semantic build for scan.
- Builders attached to the program allocate fresh IDs beyond the scanned range. Detached nodes and plain clones can have `NodeId::DUMMY`; never record these in cross-pass tables.
- `NodeId::DUMMY` equals `NodeId::ROOT` (both are `0`, the `Program` node's id). `DUMMY` probes from synthesized nodes only miss because no side table records a `Program`-level entry — never add a `Program`-keyed entry to a per-module `NodeId` table.
- Cloned post-semantic nodes can preserve the original node id unless the clone is reset or semantic information is rebuilt. Treat cloned nodes as identity-sensitive.

Two paths finalize a _clone_ of the scanned AST, produced by `EcmaAst::clone_with_another_arena` into a fresh allocator, and they satisfy the "same post-semantic AST" guarantee through different mechanisms:

- **Cache path — id preservation.** The incremental-build cache (`NormalizedScanStageOutput::make_copy`, `ScanStageCache::create_output`) hands its clones to the link stage and `ScopeHoistingFinalizer`, which reuse scan-time scoping and never re-run semantic. The clone itself must carry the scan-time ids — this is why `clone_with_another_arena` uses oxc's `clone_in_with_semantic_ids` rather than plain `clone_in`, which would reset every id to `NodeId::DUMMY` and silently break every lookup.
- **HMR path — deterministic re-derivation.** The HMR renderers in `crates/rolldown/src/hmr/hmr_stage.rs` clone and then immediately run `EcmaAst::make_semantic` on the clone, which re-stamps every `NodeId`; the ids the clone preserved are overwritten before any lookup. Lookups still hit because `SemanticBuilder` numbers nodes purely by traversal order, so an unmutated clone of the same tree shape re-derives exactly the scan-time ids. Two invariants keep this true: nothing may mutate the clone before `make_semantic` runs, and oxc's numbering must remain a pure function of tree shape (true as of oxc 0.135 — builder options such as `with_cfg` / `with_enum_eval` do not affect numbering). Breaking either shifts ids silently: the indexing lookups (`module.imports[&…]`) panic, the `.get()` lookups silently skip rewrites.

## Transferred Finalized Imports

Lazy-init ordering (`ensure_lazy_module_initialization_order` in code splitting; see [code-splitting](../code-splitting/implementation.md)) moves a finalized init statement (`var import_foo = require_foo();` or `init_foo();`) from its donor module to a later recipient module of the same chunk, via the chunk's `remove_map` and ordered `insert_map`.

- **Capture** (`transfer_import_stmt` / `transferred_import_ast` in `crates/rolldown/src/module_finalizers/mod.rs`). When the donor's finalizer rewrites a record listed in `remove_map`, it removes the statement and records it as a small owned `EcmaAst` fragment with a fresh allocator. The allocator starts with a 512-byte capacity request, growing if necessary, to avoid reserving the default 16 KiB chunk for each initializer. The fragment uses plain `clone_in` (not `clone_in_with_semantic_ids`) so it carries no donor `NodeId`s/symbol ids, and every span is reset to `SPAN`. A listed record that emits no statement (e.g. a duplicate `init_*()`) is simply removed and records nothing. A record in `copy_map` keeps its statement, and its fragment is the bare init call (`require_foo();` or `init_foo();`).
- **Insert** (`finalize_modules` in `crates/rolldown/src/stages/generate_stage/finalize_modules.rs`). After every module finalizer has run — including `finalize_inline_copies` — the fragments are cloned into the recipient AST's allocator and prepended to `program.body` in `insert_map` order. The recipient is never re-finalized: the fragment already holds canonical output names, and donor ids must never meet the recipient's side tables. `finalize_modules` prints every other module right after its finalizer, and the recipient after this insertion; nothing is reparsed or patched as text.
- **Source maps.** Because the fragment's spans are `SPAN`, codegen emits no mappings for transferred statements: they are unmapped, rather than attributed to the donor's offsets inside the recipient's source. The recipient's own tokens keep their codegen mappings, with no extra map composition.
- **Inline common chunks.** Record modules are finalized only on clones in `finalize_inline_copies`, which drops their transfer captures, and those copies are rendered before the insertion loop. Carried copies therefore never contain transferred statements, which matches the previous text-mutation behaviour.

The previous implementation stored the statement as a string and prepended it with `MagicString` after codegen (`PrependRenderedImport`, a `SourceMutation` stored on `EcmaView`), which needed a hires boundary map and an extra `collapse_sourcemaps` per recipient module. It was the only source mutation, so the generic mechanism was removed with it.

## Current NodeId-Keyed Tables

The main cross-pass side tables keyed by `NodeId` are:

- `EcmaView::imports` - import declarations, export-from declarations, dynamic `import()` expressions, and recognized `require()` call expressions.
- `EcmaView::dummy_record_set` - `require` identifier references that need the runtime helper rewrite.
- `EcmaView::new_url_references` - `new URL('...', import.meta.url)` nodes mapped to their import records and emitted files.
- `EcmaView::rolldown_file_url_references` and the generate stage's `ResolvedFileUrls` - `import.meta.ROLLDOWN_FILE_URL_<referenceId>` member expressions recorded at scan; `resolveFileUrl` hook results are keyed by `(ChunkIdx, ModuleIdx, NodeId)`, the chunk being the file that prints the module, for the finalizer's rewrite.
- `EcmaView::this_expr_replace_map` - top-level `this` expressions that should become `exports` or `undefined`.
- `MemberExprRef::node_id` and `LinkingMetadata::resolved_member_expr_refs` - namespace/member-expression resolution from scan through link to finalization.
- `EcmaView::namespace_in_checks` and `LinkingMetadata::folded_namespace_in_checks` - `'key' in ns` expressions on namespace imports, and the results the finalizer prints for the ones resolved at link time.
- `LinkingMetadata::constant_branches` - link-stage branch decisions consumed before finalization visits children, ensuring dependency pruning and emitted code agree even without minification. See [constant branches](../constant-branches/implementation.md).
- `DynamicImportExprInfo::node_id` records the dynamic `import()` node within its own module; `EntryPoint::related_stmt_infos` then carries `(ModuleIdx, …, NodeId, …)` tuples so a dynamic-import entry can be traced back across the module graph.
- Cross-module optimization state, which comes in two shapes: a per-module set of side-effect-free call expressions (bare `NodeId`, only consumed within the same module's traversal) and a graph-wide set of unreachable dynamic imports keyed by `(ModuleIdx, NodeId)` because it aggregates records from every module.

This means finalizer-generated nodes with fresh IDs do not accidentally match scan-time records. `Span` no longer needs to double as the key for these rewrite decisions.

## Where Span Still Belongs

`Span` remains the right representation for source positions. It is still used for:

- diagnostics and warnings that point at user source;
- comments, source-map ranges, directive/hashbang ranges, and TLA keyword locations;
- generated replacement spans where codegen should preserve a useful source location;
- import-record source locations, including the raw module-request span for resolver diagnostics and resolved `importer_span` for diagnostics that need to point at the full import site.

For import records, the module-request span belongs to `ImportRecordStateInit`: dependency
resolution diagnostics still need to underline the original specifier, but the span is not
carried into `ImportRecordStateResolved`. Resolved records keep `importer_span` because later
passes, such as TLA import-chain diagnostics, need a location for the resolved import edge.

For member expressions, `NodeId` is the cross-pass lookup key, but spans remain necessary as
source locations: `MemberExprRef::span` points diagnostics at the original expression, and the
finalizer applies the current member expression span to generated replacements so source-map and
diagnostic locations stay tied to the rewritten source range.

Do not add a cross-pass node side table keyed only by `Span`. If a later pass needs to identify the same AST node, prefer `NodeId`; if records from more than one module can share a table, include `ModuleIdx`.

## Pre-Scan Span Handling

`PreProcessor` does not rewrite spans for identity anymore. Pairwise span uniqueness does not back any identity table after the `NodeId` migration, so ordinary duplicate spans are left alone, and nodes created during pre-scan rewrites can keep the reserved synthetic span (`SPAN`, `0..0`).

Later passes must not use `span.is_unspanned()` to decide whether a scanner-visible node has a cross-pass record. For example, finalizing a `require()` call now relies on `EcmaView::imports.get(call_expr.node_id())`: pre-scan-created calls have semantic `NodeId`s and can hit, while finalizer-created calls receive fresh IDs and miss.

The practical rule is simple: treat `Span` as location, `NodeId` as same-AST node identity, and `(ModuleIdx, NodeId)` as cross-module node identity.

## Related

- [ast-construction](../ast-construction/implementation.md) — how rolldown builds the nodes whose identity this contract tracks; the synthetic-`SPAN` / fresh-`NodeId` discipline for synthesized nodes is shared with that doc
- [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md)
- [module-id](../module-id/implementation.md)
