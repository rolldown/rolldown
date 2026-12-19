# Module Execution Order

## Summary

`sort_modules` produces a deterministic, dependency-respecting execution order over every module in the graph. It runs as the first step of the link stage, assigns each module a monotonically increasing `exec_order: u32`, and writes the resulting module index sequence to `LinkStageOutput::sorted_modules`. Downstream stages (chunk assembly, cross-chunk link computation, render) rely on this order as the canonical "what runs before what" signal — it is the bridge between the resolved graph and every ordering decision the bundler makes.

Source: `crates/rolldown/src/stages/link_stage/sort_modules.rs`.

## Guarantees

The order is defined by a small set of rules, in precedence order:

1. **Runtime module is always first.** `sorted_modules[0] == runtime.id()` is asserted at the end of the pass. Generated helpers (`__commonJS`, `__toESM`, etc.) must be defined before any module that references them.
2. **User-defined entries execute in declaration order.** The order in which entries appear in `options.input` is preserved. Dynamic-import and emitted entries are sorted earlier, in `LinkStage::new`, on `(item.kind, module.id().as_str())`. This pass walks them in that order, except that `entry_walk_order` walks a dynamic-import or emitted entry just before a dynamic-import entry that statically imports it and can only be loaded through it, under the conditions in its doc comment.
3. **Dependencies execute before dependents, along acyclic edges.** For any non-back edge `A → B` that `sort_modules` traverses, `B.exec_order < A.exec_order`. Back edges in cycles are the exception: when the algorithm revisits an already-executed ancestor it is skipped (that's where cycle detection fires), so a module on a cycle can receive its `exec_order` before a transitive dependency further along the cycle. Downstream stages must not assume strict topological order across cycles.
4. **`require(...)` is treated as a static import.** Because ES `import` statements are hoisted, required modules are placed after static imports. Among `require` calls, the first one encountered during AST scan wins — as the doc comment shows, for:
   ```js
   () => require('b');
   require('c');
   import 'a';
   ```
   the execution order is `a → b → c`.
5. **Dynamic imports are skipped by default.** With code splitting, they become separate chunk roots. With inline dynamic imports, sorting follows them unless the static walk already guarantees early evaluation of the target.
6. **Order is relative, not global.** `sort_modules` only guarantees that dependencies precede their dependents along traversed edges. It does not claim a canonical topological order across unrelated subtrees — the order is a function of the DFS traversal rooted at entries.

The link-time constant lookup in `refine_stmt_side_effects.rs` therefore rejects imported constants within the same static-import strongly connected component, even if the exporter has a lower `exec_order`. With multiple entries or preserved modules, loading a different entry can reverse the order within the cycle and expose a `const` TDZ failure. These components are computed lazily once and shared with the analyzer reruns in cross-module optimization. An exporter outside the importer's component can still supply a constant when it precedes the importer.

The entry re-export fallback in `esm_init_obligations::collect_entry_reexported_wrapper_inits` likewise applies only to unwrapped entries. An ESM-wrapped entry initializes its static dependencies through its own wrapper in source order, including across chunks. Calling its re-export owners first in `exec_order` can enter a dependency cycle through a different module and read an uninitialized binding (issue #11231).

Cross-module optimization checks binding initialization before it removes a call to a function that `export { fn }` or `export default fn` exports (`SymbolRefFlags::ExportedSeparately`). A function declaration is initialized before the module evaluates. An initializer for a local variable must precede the statement that reads it. For an imported variable, the exporter must precede the caller and the caller must first finish all static imports.

The caller can start before a static import finishes if it is in a cycle. This applies even when it reads a binding from an exporter outside its own component. For example, `main.js` can import `a.js` and re-export `fn` from `b.js`. If `a.js` imports `fn` from `main.js`, loading `main.js` can evaluate `a.js` before `b.js`. An external module can complete a cycle through an emitted module. The initialization check treats all static paths to an external module as unknown.

With `preserveModules` and ESM output, a CommonJS chunk exports the result of its wrapper call as its default. When a cycle can call back into a Node-style importer, the linker can bind the default import of a CommonJS dependency outside that cycle directly to its chunk's default export. A hoisted function can then read `module.exports` before the importer's body runs. Strict execution order uses its own initialization wrappers (fixture `issues/12220`).

The linker checks binding reads in the entire statement, including arguments, before it relaxes the statement's side-effect flags. It also checks whether the result can run code, for example through coercion or destructuring. It keeps `while` and `do ... while` statements unless it can prove the test is false. The finalizer does not add a pure annotation for these calls, since the minifier does not have the linker's proof.

## Inline dynamic imports

For a single synchronous entry with code splitting disabled, `eager_inline_import_targets` first walks ordinary static imports in evaluation order. It marks effect-free ESM targets that finish before any top-level code can schedule an `import()`. Static cycles use the same post-order rule as the main walk. An inline `import()` of a marked target cannot start its evaluation. Following that edge during sorting could move the target ahead of its static dependencies or change how the walk enters a cycle.

An unrelated setup script can run first. Once the walk encounters a dynamic edge or a possible cycle, it stops at the next effect. A cycle can expose a hoisted function before the walk reaches all its dependencies. Earlier code can schedule an `import()` before a later dependency throws. In that case the initializer must cache the failure so the pending promise also rejects. A `require()`, CommonJS module, external or `sideEffects: false` path also ends the proof. A declared side-effect-free path can disappear while the dynamic import survives. Strict execution order, preserved modules, top-level await and `import defer` keep their usual wrapping decisions. A separate `require()` or a wrapped importer can still force a wrapper.

## Algorithm

The pass is an **iterative post-order DFS** with an explicit `execution_stack: Vec<Status>`. Using an explicit stack (rather than recursion) avoids stack overflow on deep module graphs, which are common in real-world codebases.

### Two-state stack entries

```rust
enum Status {
  ToBeExecuted(ModuleIdx),  // pre-visit: needs its deps pushed
  WaitForExit(ModuleIdx),   // post-visit: deps are done, assign exec_order
}
```

On its first real visit, a `ModuleIdx` goes through the `ToBeExecuted → WaitForExit` pair: popped as `ToBeExecuted` (pre-order), its own `WaitForExit` (post-order sentinel) is pushed, then its dependencies are pushed above it. When the sentinel is popped, every transitive dependency has already been assigned a lower `exec_order` — the iterative equivalent of "assign order after returning from the recursive call." Later incoming edges may push additional `ToBeExecuted(id)` entries for the same module (e.g. the second importer in a diamond); these are popped and short-circuited by the `executed_ids` membership check rather than re-entering the pre/post pair. The complexity section below spells out the consequences for the total push count.

### Seeding the stack

```rust
let mut execution_stack = self
  .entry_walk_order()
  .into_iter()
  .rev()
  .map(Status::ToBeExecuted)
  .chain(iter::once(Status::ToBeExecuted(self.runtime.id())))
  .collect();
```

Entries are pushed **in reverse**, then the runtime is pushed **last** — because a `Vec` stack pops from the end, this makes the runtime pop first and entries pop in the order `entry_walk_order` returns. The `.rev() + chain` pair pins down rule (1), and `entry_walk_order` pins down rule (2).

### Visiting dependencies

On `ToBeExecuted(id)`:

- If `id` is already in `executed_ids`, it is skipped (may trigger a cycle diagnostic; see below).
- Otherwise, `id` is inserted into `executed_ids`, a `WaitForExit(id)` sentinel is pushed, and the module's import records are filtered and pushed in reverse:
  ```rust
  rec.kind.is_static()
    || (self.options.code_splitting.is_disabled()
      && rec.kind.is_dynamic()
      && !rec.resolved_module.is_some_and(|idx| eager.has_bit(idx)))
  ```
  `.rev()` preserves the source-order of imports after the stack reverses them.

On `WaitForExit(id)`: assign `module.exec_order = next_exec_order`, push onto `sorted_modules` if it's a `Module::Normal`, increment the counter, and remove the stack-index bookkeeping entry. External modules get an `exec_order` but do not appear in `sorted_modules` (only normal modules are emitted by the chunk pipeline).

### Circular-dependency detection

Cycles are detected opportunistically and only reported when the user opts in via `options.checks.contains(EventKindSwitcher::CircularDependency)`.

The key bookkeeping is `stack_indexes_of_executing_id: FxHashMap<ModuleIdx, usize>`, which records the position of each module's `WaitForExit` sentinel while it is live on the stack. When `ToBeExecuted(id)` is popped for an already-executed `id`:

- If `stack_indexes_of_executing_id` still has an entry for `id`, the module is a **back edge** — we're currently in the middle of processing it deeper in the DFS. The cycle is recovered by slicing the stack from that index to the top and collecting every `WaitForExit` variant along the way (those are the modules on the active DFS chain).
- If `id` is executed but not in the map, it's a **cross edge** — already finished, no cycle.

Cycles are deduplicated via `FxHashSet<Box<[ModuleIdx]>>` and emitted as `BuildDiagnostic::circular_dependency` warnings (not errors) at the end of the pass.

### Modules that an earlier module can reach

In a cycle, a module can run before a module that it uses. For example, `c.js` imports `d.js` and has a function that calls `require('./lib.js')`. `d.js` imports that function from `c.js` and calls it. The order is `d → lib → c`, so `d.js` calls `init_lib()` before `lib.js`.

`reachable_since` records this. A back edge to an executing module `A` opens a window, and the window ends when `A` gets its `exec_order`. All modules that finish in the window are dependencies of `A`, so the module with the back edge can reach them. A path to a module with a higher `exec_order` always has a back edge, so a module outside the window cannot reach them early. Each module of the window gets the `exec_order` at the start of the window. Windows that overlap become one window (`open_cycle`).

`exec_order` does not change for these modules. Only the renderer uses the data (`GenerateStage::plan_declarations` in `crates/rolldown/src/stages/generate_stage/place_declarations.rs`). A wrapper is a `var` (`var init_lib = __esmMin(...)`), and its declaration runs no module code. When a module that runs code at its place is before the wrapper in the chunk, and is in the same window, the wrapper goes before the first such module of the chunk. An ESM JSON module moves in the same way, because it declares only data and is the only module without a wrapper that a wrapped module can import. All other modules stay in `exec_order` (fixture `cjs_compat/require_in_import_cycle`).

This covers a cycle in one chunk. If the chunks import each other, the wrapper can be in a chunk that has not run yet. This needs `strictExecutionOrder`. `preserveModules` still fails, also with `strictExecutionOrder`. Each file calls its own `init` at the top level, so `d.js` calls `f()` before `lib.js` has run.

### Complexity

Each module has exactly one real visit — one `WaitForExit` push and one `exec_order` assignment. `ToBeExecuted` pushes, by contrast, are per-edge: the module is pushed once per incoming edge (static import, retained dynamic import when code splitting is disabled, or initial seed from the entry list / runtime), and any push past the first is popped and skipped cheaply via the `executed_ids` membership check. In a diamond `A → C, B → C`, C gets two `ToBeExecuted` pushes and one `WaitForExit` push.

Overall work is O(N) real visits plus O(E) dependency pushes-and-skips, so total O(N + E), with constant-time hash set membership. `FxHashSet::with_capacity(module_count)` avoids rehashing on `executed_ids`.

`entry_walk_order` adds one walk over the static imports of the entries, O(N + E) with a bit set. Only when the walk from a dynamic-import or emitted entry reaches another entry does it build the import graph and its dominator tree (petgraph's `simple_fast`, quadratic in the worst case), and then walk the static importers of the modules involved, O(N + E), once for each module that the walk reaches and that dominates the walked entry.

## Downstream Consumers

`exec_order` and `sorted_modules` are consumed in several places:

| Consumer                                         | Use                                                                                                                            |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------ |
| `generate_stage/code_splitting.rs`               | Iterates `sorted_modules` to assign modules to chunks; compares `exec_order` to order entry-vs-common chunks deterministically |
| `chunk_graph.rs`                                 | Sorts modules within a chunk by `exec_order` (also used as tiebreaker after side-effect-free leaf grouping)                    |
| `generate_stage/compute_cross_chunk_links.rs`    | Orders cross-chunk imports for stable output                                                                                   |
| `generate_stage/manual_code_splitting.rs`        | Uses exec order as a stable seed for user-defined chunk groupings                                                              |
| `ecmascript/ecma_generator.rs`                   | Carries `exec_order` through to render so output module sequences stay deterministic                                           |
| `stages/link_stage/cross_module_optimization.rs` | Walks `sorted_modules` for deterministic iteration over the graph                                                              |

Because so many later stages key off `exec_order`, any change to the traversal rules here is an observable output change across the entire bundler. That's also why `sort_modules` is the very first step in `LinkStage::link` — it must happen before any stage that reads the field.

## Invariants

- `module.exec_order == u32::MAX` before the pass (asserted via `debug_assert!` on assignment). This catches double-sort and bypassed traversal.
- `sorted_modules.first() == Some(runtime.id())` (asserted at the end of the pass).
- A module may appear in `execution_stack` under `Status::WaitForExit` at most once concurrently; `stack_indexes_of_executing_id.contains_key(&id)` is asserted to be false before insertion.
- `sorted_modules` contains every `Module::Normal` reachable from the entries or runtime. External modules get an `exec_order` but are not pushed into `sorted_modules`.

## Unresolved Questions

- **Cycle reporting granularity.** Only one cycle per "entry point into the SCC" is reported — cycles sharing a back edge through different paths may be collapsed. If users want complete SCC reporting, Tarjan's algorithm would be the right tool, but it's heavier and rarely needed.

## Related

- [code-splitting](../../code-splitting/implementation.md) — consumes `exec_order` for chunk assembly
- [runtime-helpers](../../runtime-helpers/implementation.md) — the runtime module whose "always first" guarantee this pass provides
- `crates/rolldown/src/stages/link_stage/sort_modules.rs` — implementation
- `crates/rolldown/src/stages/link_stage/mod.rs` — `LinkStage::link` pipeline ordering
