# CommonJS require tracking — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

The feature has three parts:

1. **The option** `treeshake.commonjs: boolean | { requireUsage?: boolean }`, from the TypeScript API to `NormalizedTreeshakeOptions::commonjs_require_usage()`.
2. **The scanner analysis**, per module. It writes `EcmaView::require_named_reads`: for each tracked `require()` import record, the names that its result reads.
3. **The inclusion step**, for the whole program. When a statement with a tracked record joins, the step includes only the read exports of the target module.

Two smaller parts support them: the `NeverReadsThis` flags on CommonJS facade symbols, and the getter rule of the namespace object in the finalizer.

One more part runs without the option: [the `require()` rule](#the-require-rule) removes a statement whose only side effect is to run required modules with no side effects, when no other code can run those modules.

## The option

| layer       | file                                                                             | item                                                                                           |
| :---------- | :------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------- |
| TypeScript  | `packages/rolldown/src/types/module-side-effects.ts`                             | `CommonjsTreeshakingOptions`, `TreeshakingOptions.commonjs`                                    |
| TypeScript  | `packages/rolldown/src/utils/validator.ts`                                       | a union of a boolean and `{ requireUsage }`                                                    |
| NAPI        | `crates/rolldown_binding/src/options/binding_input_options/binding_treeshake.rs` | `BindingTreeshakeCommonjs`, `Either<bool, BindingTreeshakeCommonjs>`                           |
| Rust        | `crates/rolldown_common/src/inner_bundler_options/types/treeshake.rs`            | `CommonjsTreeshakeOption`, `CommonjsTreeshakeConfig`, `commonjs()`, `commonjs_require_usage()` |
| test config | `crates/rolldown_common/src/inner_bundler_options/mod.rs`                        | the `commonjs` deserializer for `_config.json`                                                 |

`commonjs_require_usage()` is true only when tree shaking is on, CommonJS tree shaking is on and `requireUsage` is `true`. When it is false, the scanner records nothing, and every `require()` record is untracked.

## The scanner

Source: `crates/rolldown/src/ast_scanner/require_usage.rs`. The output type is `RequireNamedRead { name, called }` in `crates/rolldown_common/src/types/require_named_read.rs`.

`EcmaView::require_named_reads` maps an `ImportRecordIdx` to a list of reads. A record with an entry is tracked, and an empty list reads nothing. A record with no entry is untracked. `finalize_require_usage` sorts each list by name, removes duplicate names and keeps `called` when any duplicate has it.

### Hooks

| hook                                                                      | function                                | job                                                                          |
| :------------------------------------------------------------------------ | :-------------------------------------- | :--------------------------------------------------------------------------- |
| the `"require"` arm in `impl_visit.rs`, when the identifier is the callee | `track_require_call`                    | starts to track a call                                                       |
| `visit_identifier_reference`                                              | `track_require_binding_reference`       | adds the reads of one reference to a require binding, or untracks the record |
| `scan()`, after `visit_program`                                           | `finalize_require_usage`                | the `eval` rule, the count check, sort and dedup, the `NeverReadsThis` copy  |
| `visit_assignment_expression`                                             | `record_commonjs_export_alias`          | records `exports.foo = bar`                                                  |
| `mark_functions_never_reading_this`                                       | `mark_commonjs_export_never_reads_this` | flags `exports.foo = function () {}` and `exports.foo = () => {}`            |

`process_global_require_call` returns the `ImportRecordIdx` of the call, so that the `"require"` arm can start tracking.

### Forms that are tracked

| form                                                                                      | reads        |
| :---------------------------------------------------------------------------------------- | :----------- |
| `require('./a.js');` (the record has `IsRequireUnused`)                                   | none         |
| `require('./a.js').foo`, `require('./a.js')['foo']`, `require('./a.js')?.foo`             | `foo`        |
| `const { foo, bar: baz } = require('./a.js')`                                             | `foo`, `bar` |
| `const lib = require('./a.js')`, and each reference is `lib.foo` or `const { foo } = lib` | each name    |

`let` and `var` bindings are tracked too. `is_trackable_require_binding` accepts a binding when all of these are true:

- The declaration is `var`, `let` or `const`. `using` reads `Symbol.dispose` from the value.
- The declaration is not exported.
- The symbol has one declaration, so `symbol_redeclarations` is empty.
- No reference writes the symbol.

`member_read` accepts a member read whose name `exact_property_name` gives (see [Exact export names](#exact-export-names)). A write or a `delete` (`member_expr_write_kind`) is not a read. `member_is_called` in `ast_scanner/mod.rs` sets `called` when the read is the callee of a call or the tag of a tagged template, through parentheses and optional chains.

`object_pattern_reads` accepts an identifier key, a string key and a template key with no expressions, as in ``{ [`foo`]: x }``. It returns `None` for a rest element and for any other key. oxc's `PropertyKey::static_name` converts a number key with the Rust conversion, for example `'1000000000000000000000'` for `1e21`, but JavaScript gives `'1e+21'`.

### Forms that are untracked

Any other reference makes the record untracked. The `untracked` fixture has one case for each of these: a call argument, a computed key, `in`, an object rest, a reassigned `let`, a write through the binding, a `delete` through the binding, a read before the declaration, an exported binding, `typeof lib`, a binding assigned later, `require() || {}`, a spread, `for…in`, number keys in a pattern and a regex key.

A direct `eval` in the module clears every record, because `eval` can read any binding.

### The count check

`RequireBinding::named_reads` counts the references that `track_require_binding_reference` accepts. `finalize_require_usage` compares the count with `get_resolved_reference_ids(symbol).len()`. A reference that the scanner does not accept, or does not see as a reference to the binding, makes the two counts differ. The record is then untracked. An example is a reference before the declaration: the scanner visits it before it registers the binding.

### The `NeverReadsThis` flags of CommonJS facades

The flags exist only when the option is on.

- `mark_commonjs_export_never_reads_this` flags the last facade symbol of `foo` for `exports.foo = function () {}` and `exports.foo = () => {}`. `mark_functions_never_reading_this` calls it only for a statement with no `this` inside a function or a class.
- `record_commonjs_export_alias` records `exports.foo = bar` for a root binding `bar`. `finalize_require_usage` then copies `NeverReadsThis` from `bar` to the facade of `foo`.

An arrow function reads the `this` of the module scope, which is the exports object. The flag is still correct for the `this` of the call. The read through the module-scope `this` is handled by the next section.

### A top-level `this` of a CommonJS module

This part runs with all options, because it fixes the default behavior (see [design.md](./design.md#fixes-of-the-default-behavior)). `visit_this_expression` calls `record_top_level_this_usage` in `cjs_export_analyzer.rs` for each `this` that is not inside a function or a class:

- `this.foo` that is not called, written or deleted, with a name that `exact_property_name` gives: the scanner records `foo` in `top_level_this_reads`.
- `this` as the left operand of `&&`: a test only. The exports object is always truthy.
- Any other use, for example `this[/a/ig]`: the scanner sets `top_level_this_reads` to `None`.

The module kind is known only after the visit. Thus `scan()` applies the result only to a CommonJS module. Each name adds one read to `cjs_named_exports_usage`, so `can_be_removed()` is false for that export. A `None` sets `UnknownExportsRead`, so the module is not `SafelyTreeshakeCommonjs`.

### Exact export names

This part runs with all options too. `exact_property_name` in `cjs_export_analyzer.rs` gives the name of a member key only when the source gives the exact key: `a.foo`, `a['foo']` or ``a[`foo`]``. oxc's `static_property_name` also gives the source text of a regex key, but `a[/x/ig]` uses the key `'/x/gi'`. A name with a lone surrogate gives `None`, because rolldown stores export names as UTF-8. Three functions use it:

- `member_read`: any other key makes the record untracked.
- `record_top_level_this_usage`: any other key is an unknown read.
- `check_assignment_target_property`: any other key is a computed write, `ExportsPropWrite("*")`, so the module is not `SafelyTreeshakeCommonjs`.

`check_assignment_target_property` also gives `ExportsPropWrite("*")` for a write of `exports.__proto__` or `exports['__proto__']`. That write sets the prototype of the exports object, so a name with no own export can have an inherited value, for example from a getter that reads other exports through `this`. Other forms that set the prototype already stop CommonJS tree shaking: `Object.setPrototypeOf(exports, proto)` is a read of `exports`, and `module.exports.__proto__ = …` is a use of `module`.

`visit_assignment_expression` names the facade of `exports.foo = …` with `MemberExpression::static_property_info`, which gives no regex key either. `mark_commonjs_export_never_reads_this` uses the same function to find the facade.

## The inclusion step

Source: `crates/rolldown/src/stages/link_stage/tree_shaking/include_statements.rs`.

`handle_include_statement` calls `scan_import_records_for_export_usage` for each included statement. The function decides for each import record of the statement.

### A CommonJS target

In this order:

1. An `Import` record: no action. The `import` path resolves its member reads.
2. A `TopLevelPureDynamicImport` record of a side-effect-free module: no action.
3. The re-export record of `module.exports = require('./a.js')`, from `cjs_reexport_import_record_ids`: no action. A module with more than one re-export record bails out the target. Only the re-export record is exempt. The other `require()` records of the module go to the next steps.
4. A tracked `Require` record: `include_cjs_require_named_reads` pushes `WorkItem::Symbol` for the facade symbol of each read name.
5. Any other record: the target goes into `bailout_cjs_tree_shaking_modules`, and the module keeps every export.

`include_cjs_require_named_reads` returns `false`, and step 5 runs, when one of these is true:

- The target is not `SafelyTreeshakeCommonjs`.
- A read name resolves to an export that did not come from CommonJS.
- A called name resolves to an export without `NeverReadsThis`.
- A called name has no export, for example `lib.hasOwnProperty('foo')`.

A read name with no export needs no symbol. Only a name with one static `exports.foo = …` write gets a facade in `resolved_exports`, and the scanner marks the writes of any other name `UnknownSideEffect`, so they stay. The name cannot get an inherited value from a removed write either, because a write of `exports.__proto__` stops CommonJS tree shaking for the module.

### An ES module target

A tracked `Require` record gives a narrow namespace when `include_esm_require_named_reads` returns `true`. Any other record to the target adds the target to `whole_namespace_modules`, and the namespace is then not narrow for this statement.

`include_esm_require_named_reads` returns `false` for the exclusions in [design.md](./design.md#6-an-es-module-target-narrows-only-when-the-namespace-lists-all-its-names), and for a called name whose canonical symbol has no `NeverReadsThis`. Otherwise it handles each read name:

1. It skips a name that the namespace object does not have. A name has a getter only when `sorted_and_non_ambiguous_resolved_exports` maps it to `false`, which is the filter of `canonical_exports(false)`.
2. It calls `retain_forwarding_declarations` and `push_symbol_and_check_cjs_bailout` for the export symbol. These are the same steps that `handle_include_statement` does for a reference of the namespace statement. For example, `export { default } from './a.cjs'` gives the whole `module.exports` of `a.cjs`, and `check_cjs_bailout` keeps every export of `a.cjs`.

### The narrow namespace statement

The `require()` statement references `namespace_object_ref` (see [`../linking/reference-needed-symbols/implementation.md`](../linking/reference-needed-symbols/implementation.md)). For a narrow namespace, the reference loop pushes that ref with `SymbolIncludeReason::RequireNamedReads`, and it does not call `retain_forwarding_declarations` for it. That call would include the namespace statement with every export.

`handle_include_symbol` then does this:

- It calls `demand_esm_initialization` with `retain_forwarding: false`, for the same reason.
- It calls `include_namespace_stmt_without_exports`. This function sets the bit of the namespace statement, adds the module to `narrowly_included_namespaces`, and pushes the references of the statement that are not exports. In practice that is `__exportAll`.

A later full include of the namespace statement, for example from `import * as ns` that reads `ns` as a value, finds the bit set. The guard at the top of `handle_include_statement` removes the module from `narrowly_included_namespaces` and handles the statement in full. The `narrow_then_full` and `full_then_narrow` cases of `esm_target` test both orders.

`IncludeContext::new` starts with an empty `narrowly_included_namespaces` for both regular and simulated facade inclusion. The symbol cache leaves the full inclusion bit clear for `RequireNamedReads`, so a later full read still visits the namespace declaration.

## The finalizer

`crates/rolldown/src/module_finalizers/mod.rs` renders the namespace object. It emits a getter for an export in `retained_export_symbols`, and for a constant that `is_bypassed_inlined_constant` skips in the inclusion step. That second rule must stay the same as the bypass: a constant that is not used and not skipped has no declaration in the output. Before this change, the rule did not check the smart `inlineConst` mode, and a narrow namespace got `dead: () => dead` with no declaration of `dead`.

A constant that is always inlined keeps its getter in a narrow namespace, for example `safeUnread: () => 1` in `esm_target`. The inclusion step does not mark such a constant as used, so the finalizer cannot tell a read name from an unread name.

## The `require()` rule

This part runs when CommonJS tree shaking is on, with or without `requireUsage`. For the reasons, see [design.md](./design.md#8-a-require-call-has-the-side-effects-of-the-required-module).

### The scanner mark

1. The `"require"` arm in `impl_visit.rs` pushes the node ID of the `require` callee of each call with an import record into `current_stmt_require_callees`. The list is `None` unless `options.treeshake.is_some() && options.treeshake.commonjs()` is true. `commonjs()` alone is also true when tree shaking is off.
2. After `visit_statement` of each top-level statement, `mark_require_only_side_effect` runs. When the list is not empty and the statement has `UnknownSideEffect`, `retain_require_callees_with_unused_result` (`stmt_eval_analyzer/unused_require_result.rs`) keeps only the callees of the calls in a safe position (see below). When callees remain, the function analyzes the statement again with `StmtEvalAnalyzer::with_resolved_require_callees`. When the result equals the flags without `UnknownSideEffect`, it sets `StmtInfoMeta::RequireOnlySideEffect`. Then it clears the list.

In the second analysis, `manual_pure_functions` gives `true` for each listed callee. Oxc asks this hook about the callee of each call that it judges, and then it checks only the arguments. A side effect in another argument, as in `require('./a', foo())`, still counts.

A position is safe when the statement stores, discards or tests the result of the call, or reads a property of it:

- an expression statement, and the init of a `var`, `let` or `const` declarator with a plain name, also after `export`
- a statement in a block, an `if`, a label or a `try`, and the test of an `if`
- an element of a sequence, the test or a branch of `?:`, and an operand of `||`, `&&` or `??`
- the right side of `=`, `||=`, `&&=` or `??=` with a simple target
- the operand of `!`, `typeof` or `void`
- the object of a member read. Oxc judges the read with `propertyReadSideEffects`.
- an array element, and the value of a plain object property
- a statement in the body of an IIFE, as in `(() => { require('./a'); })()`, because oxc judges that body
- the argument of a `return`. The value of a `return` in an IIFE goes to the call, and the filter enters an IIFE only from a safe position. A top-level CommonJS `return` remains a side effect even if the argument is pure (fix 5 in [design.md](./design.md#fixes-of-the-default-behavior)).

Any other position can run code of the required module, so the call stays a side effect there. A pattern iterates the result or reads its properties (`const [a] = require('./a')`). An operator, a template literal or a call can convert the result with `valueOf` or `toString` (`String(require('./a'))`). Oxc counts some of these uses of an unknown value as side-effect free, for example `String(x)`, `isNaN(x)`, `parseInt(x)` and `Math.max(x)`, and `analyze_var_decl` counts `const [a] = x` the same way. Thus the filter does not depend on these rules. `test_resolved_require_calls` checks both kinds of position.

Two details of the second analysis:

- It uses no constants. The visit added the constants of the statement, and a statement must not see its own constants. Without constants, the analysis can only find more side effects.
- The comparison includes `PureCjs`. A walk stops at the first `UnknownSideEffect`, so the first analysis can stop at a `require()` call before a later `PureCjs` write, as in `{ require('./a'); exports.a = 1; }`. The two results then differ, and the statement keeps its side effect.

The second analysis is the cost of the rule. It runs one time for each statement that has both `UnknownSideEffect` and a `require()` call with an import record.

Two later steps of the scan set `UnknownSideEffect` for another reason, so both remove `RequireOnlySideEffect`: the rule for a locally used CommonJS export facade, and the rule for a CommonJS export write in an ES module (fix 6 in [design.md](./design.md#fixes-of-the-default-behavior)).

`check_pure_cjs_export` in `stmt_eval_analyzer/mod.rs` gives `PureCjs` to `module.exports = …` too (`CjsExportWrite::ModuleExports`). That write reads the global `module`, so it also sets the `GlobalVarAccess` order reason, and `EagerEvaluationOrderReasonCollector` walks its target. The analyzer asks `check_pure_cjs_export` only for `=`, `||=`, `&&=` and `??=`. A compound operator such as `+=` converts the old value, so that write is an unknown side effect (see principle 8 in [design.md](./design.md#8-a-require-call-has-the-side-effects-of-the-required-module)). `exports.__proto__ = …` gets no `PureCjs` either: it sets the prototype of the exports object, and a setter of that prototype runs for a later `exports.foo = …` write.

### The ownership check

A marked statement keeps its mark only when no other code can run the modules that it requires (principle 8 in [design.md](./design.md#8-a-require-call-has-the-side-effects-of-the-required-module) gives the reason). `unmark_require_calls_of_shared_modules` in `crates/rolldown/src/stages/link_stage/tree_shaking/require_only_side_effects.rs` makes this check. `link()` runs it before `determine_side_effects`.

1. The step collects the marked statements. With no marked statement, it stops.
2. It counts the importers of each module from the import records of all modules, of all kinds. The count does not use `importers_idx`, because that set leaves out lazy-compilation proxies. An importer is `None`, `One(module, records)` or `Many`. Each entry in `LinkStage::entries` is `Many`, because an entry runs without an import record. These entries include the user entries, the emitted chunks and the dynamic-import entries.
3. For each record of a marked statement, the required module passes when its importer is `One` with the module of the statement, and the statement holds all of those records. Each module that the required module imports must also be owned.
4. A module is owned when its importer is `One`, and each module that it imports is owned. Thus a module of a cycle is never owned. `is_owned` keeps the result for each module, and it walks with a stack, not with recursion, because a chain of `require()` calls can be long.
5. When a statement fails, the step removes `RequireOnlySideEffect`. When the module verdict was `Analyzed(false)`, the step sets `Analyzed(true)` in the module and in `scan_time_side_effects`, because `recompute_analyzed_side_effects` starts again from that scan-time value. These changes go to the scan output that the link stage owns. The cache of an incremental build keeps a different copy (`make_copy` after a full scan, `ScanStageCache::create_output` after a partial scan), so the next build starts from the scan values again.

The check uses only the module graph, not the side effects of the modules. In one step, `is_owned` visits each module at most one time. Its limit is a module that two importers share, for example a helper of two leaves of a barrel. Such a module is never owned, also when it has no side effects and reads no state. A statement that requires it stays.

### The module verdict

`StmtInfo::has_side_effect_for_module_verdict` is false for a statement with `RequireOnlySideEffect`. `lazy_check_side_effects` in `ecma_module_view_factory.rs` and `recompute_analyzed_side_effects` use it. The ownership check runs after the scan and before the link stage reads a verdict, and it corrects the verdict of each module where it removes a mark. `determine_side_effects` adds an edge for each import record with a resolved module, `Require` records included, and it carries the side effects of each importee to its importers.

### The link stage

`reference_needed_symbols` removes `UnknownSideEffect` from a statement with `RequireOnlySideEffect` when each import record of the statement is a `Require` record of a module with no side effects. A statement with any other record keeps the flag, for example a statement that also has an external `import` in a CommonJS output. Each mark that reaches this step passed the ownership check.

The link stage runs `cross_module_optimization`, `refine_stmt_side_effects_with_imported_constants` and `recompute_analyzed_side_effects` before `reference_needed_symbols`, so the step reads the final verdicts. The first two passes write new flags for some statements. Both only remove side effects, so `RequireOnlySideEffect` stays true for the new flags. The fresh analysis of `cross_module_optimization` does not know the ES module rule of fix 6, so that pass applies the rule again. The `esm_global_write_cross.js` case of `commonjs_unused_require` tests this.

The dead code elimination before the scan splits a `var` list with unused bindings into one expression statement for each initializer. Thus each `require()` call of `var a = require('./a'), b = require('./b');` gets its own statement and its own decision. The `commonjs_unused_require` fixture uses a sequence to test one statement with two records.

## Interactions

- **Code splitting.** `called_export_may_read_this` in `create_exports_for_ecma_modules.rs` returns `true` for every module that is not an ES module. Thus the CommonJS facade flags do not change the code-splitting decisions.
- **Cross-chunk links.** `compute_cross_chunk_links.rs` reads `referenced_symbols` of the included statements. The `require()` statement keeps its reference to `namespace_object_ref`, so the namespace object stays linked across chunks. A narrow namespace statement still references every export, but `cross_chunk_symbol_is_live` drops a symbol that is not used. Thus no chunk imports an unread export.
- **Constants.** A require read does not join `resolved_member_expr_refs`, so the finalizer inlines no CommonJS constant through a require binding. The inclusion bypass does not apply to CommonJS export constants, because their `commonjs_export` is `true`. A change that inlines such reads must keep both rules the same.
- **JSON.** A JSON object has one lazy `module.exports` assignment. `scan_import_records_for_export_usage` collects the union of named reads in `required_json_keys`. A whole-object use sets the value to `None` permanently. After inclusion, `prune_required_json` removes unused top-level keys from the literal. See [JSON modules](../json-modules/implementation.md).

## Fixtures

All in `crates/rolldown/tests/rolldown/tree_shaking/`. Each `_test.mjs` checks the output text and then runs `dist/main.js`. `commonjs_unused_require` has no `_test.mjs`: its `main.js` checks the run with `node:assert`.

| fixture                                | covers                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| :------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `commonjs_require_usage/basic`         | the first example of the RFC                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `commonjs_require_usage/link_forms`    | each tracked form, the `__esModule` flag, `let`, `var`, a nested scope, optional chains, a bare `require()`                                                                                                                                                                                                                                                                                                                                          |
| `commonjs_require_usage/untracked`     | each untracked form                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `commonjs_require_usage/this_call`     | the `this` rule, aliases, a call of a name without an export, a name written twice, a lexical `this`                                                                                                                                                                                                                                                                                                                                                 |
| `commonjs_require_usage/two_importers` | the union, with a late importer in a dynamic entry                                                                                                                                                                                                                                                                                                                                                                                                   |
| `commonjs_require_usage/cjs_reexport`  | the re-export exemption; variant `require-usage-off` (`commonjs: true`) for the default behavior                                                                                                                                                                                                                                                                                                                                                     |
| `commonjs_require_usage/bailouts`      | `eval`, an entry target, a `__proto__` write through `import` and `require()`, a write with a regex key                                                                                                                                                                                                                                                                                                                                              |
| `commonjs_require_usage/esm_target`    | the narrow namespace, its exclusions, forwarding (with an unread forwarded name), the CommonJS bailout through `export { default }`, two importers, both include orders, the constant getters, JSON                                                                                                                                                                                                                                                  |
| `commonjs_top_level_this`              | the top-level `this` fix with the default options, a read with a regex key                                                                                                                                                                                                                                                                                                                                                                           |
| `commonjs_unused_require`              | the `require()` rule with the default options: modules with no side effects, a `"sideEffects": false` package, an external, an owned tree, one statement with two records, a named read, a result that a pattern iterates or a call converts, a compound `module.exports` write, a `__proto__` setter; the ownership check for a module that a later call runs, a shared dependency, a cycle and the module verdict of an `import`; fixes 4, 5 and 6 |

Each variant is one more build and one more `_test.mjs` run, so a fixture has a variant only when no other build covers its path:

- `require-usage-off` of `cjs_reexport` is the only build that runs the re-export exemption fix with the default options.
- `require-usage` of the existing fixture `crates/rolldown/tests/rolldown/issues/6660`: the option removes an unread export that holds an `import()`, so the dynamic entries `c.js` and `e.js` go away. No other build has a dynamic entry that only an unread export reaches.
- `require-usage` of the existing fixture `crates/rolldown/tests/rolldown/function/wrapped_esm_init_interop/namespace_liveness_gating`: two bare `require()` calls give empty narrow namespaces in a chunk that two entries share, and `_test.mjs` checks the init order.
- `commonjs-off` of `commonjs_unused_require` is the only build that sets `treeshake.commonjs: false`. With the gate off, the scanner never sets `RequireOnlySideEffect`, and every `require()` call stays.

The other variants were tried and removed, because they run no new path:

- An option-off variant of another fixture runs only the default path.
- `preserveModules` cannot change what a read keeps (see design.md). A CommonJS target in its own chunk is already the `shared.js` chunk of `two_importers`. The check that drops an unread export from the links of a chunk also runs on a symbol of the same chunk, so the base build of `esm_target` runs it for `deadForwarded`.
- With `format: 'cjs'`, only the import of `node:assert` changed in `link_forms`.

The Rust fixtures read the option from `_config.json`, so they do not use the binding. The Node fixture `packages/rolldown/tests/fixtures/tree-shake/commonjs-require-usage` gives the object form through `rolldown()` and checks that an unread export goes away.

### Adapted fixtures

These fixtures test another feature through a `require()` call of a module with no side effects. The `require()` rule removed that call, so each module got a side effect, and the fixture tests its path again. All paths are in `crates/rolldown/tests/rolldown/`.

| fixture                                                                | change                                                          |
| :--------------------------------------------------------------------- | :-------------------------------------------------------------- |
| `code_splitting/format_cjs_with_esm_require_esm`                       | `console.log('esm')` in `esm.js`                                |
| `code_splitting/issue_8184`                                            | `console.log('x')` in `x.js`                                    |
| `function/advanced_chunks/user_entry_absorbs_group_keeps_import_order` | `console.log('h')` in `h.cjs` keeps the runtime in `group-h.js` |
| `function/resolve/alias_to_node_builtin_module`                        | `main.js` logs the `require()` result                           |
| `issues/10999`, `issues/10999_json_array`                              | `console.log('a')` in `a.js`                                    |
| `issues/10999_unwrapped_importer`                                      | `console.log('w')` in `w.js`                                    |
| `issues/3367`                                                          | `console.log('foo')` in `foo.js`                                |
| `issues/5870`                                                          | `console.log('commonjs')` in `commonjs.cjs`                     |
| `issues/8361`, `issues/8361_2`                                         | `console.log('cjs')` in `cjs.js`                                |
| `issues/8950`                                                          | `console.log('createIcon')` in `createIcon.js`                  |
| `misc/polyfill-require-disabled`                                       | `main.js` logs the `require()` result                           |

## Related

- [design.md](./design.md) — the principles and trade-offs behind this
- [`../linking/reference-needed-symbols/implementation.md`](../linking/reference-needed-symbols/implementation.md) — the `Require` arm and `retain_forwarding_declarations`
