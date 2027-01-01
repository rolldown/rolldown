# Advanced Tree Shaking — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

The analysis lives in `crates/rolldown/src/stages/link_stage/tree_shaking/advanced/`. The
inclusion engine in `include_statements.rs` owns it as `IncludeContext::advanced` and calls it at
five hooks. After the inclusion fixpoint, the link stage writes the decisions back into the
statement infos, and the module finalizer applies the AST edits.

| File                                         | Contents                                                                                                                                                                                                                                                                                          |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `advanced/mod.rs`                            | `AdvancedTreeShaking`: candidates, walked statements, passes, gated writes, the reference filter, the namespace statement, and the output                                                                                                                                                         |
| `advanced/env.rs`                            | `Env` (the inputs, the option flags, and the cycle reaches) and `ModuleFacts` (declarations, hoisted functions, holders, first reach, cycles), init safety, namespaces, the oxc context                                                                                                           |
| `advanced/facts.rs`                          | `State` (the facts and the per-pass caches), `PathTree`, `BindingFacts`, `EntityFacts`, call records (`CallArgs`), parameters, locals, and the summaries of the depth retry                                                                                                                       |
| `advanced/value.rs`                          | The value evaluator: `Value`, `Lit`, `ObjValue`, `ArrValue`, `FnValue`, `ClassValue`, `RegExpValue`, operators, slots, prototypes, parameter values, local values, return values, and the depth retry                                                                                             |
| `advanced/effects.rs`                        | The effect checker (`Cx`, calls, `new`, reads, writes, `delete`) and the write deopts                                                                                                                                                                                                             |
| `advanced/classes.rs`                        | Classes, constructors, function properties, and `this`: class slots, static and instance member effects, `prototype_owner`, `construct_effects`, and `ctor_args_fn`                                                                                                                               |
| `advanced/builtins.rs`                       | Calls of builtin methods of known values (with arities), `Symbol()`, `Symbol.for`, `Object.freeze`, `Object.defineProperty`, `Object.defineProperties`, `Object.values`, `Object.entries` (also through a binding), `new` of `ArrayBuffer` and typed arrays, conversions, and the ECMA-402 checks |
| `advanced/walk.rs`                           | `Walker` (demand, exclusions, rewrites, `catching`), `EscapeVisitor`, and `on_direct_eval`                                                                                                                                                                                                        |
| `advanced/collect.rs`                        | `RefCollector` for excluded parts, `LocalTdz`, `CaughtParams`, `creates_only`, and syntactic finders (`this`, `arguments`, `return`, `var`, class opacity, methods, instance elements, catching `try`, held definitions)                                                                          |
| `types/tree_shaking_rewrites.rs`             | `TreeShakingRewrites`, stored in `LinkingMetadata::tree_shaking_rewrites`                                                                                                                                                                                                                         |
| `module_finalizers/tree_shaking_rewrites.rs` | The finalizer edits                                                                                                                                                                                                                                                                               |
| `tree_shaking/include_statements.rs`         | The hooks, `run_advanced_passes`, and `apply_advanced_tree_shaking`                                                                                                                                                                                                                               |
| `tree_shaking/dynamic_entries.rs`            | An `import()` in an excluded part does not keep its dynamic entry alive. Recheck pending entries after each pass.                                                                                                                                                                                 |
| `refine_stmt_side_effects.rs`                | `ImportCycles`: `is_in_cycle`, `same_cycle`, and `component`                                                                                                                                                                                                                                      |

## Option plumbing

`InputOptions.experimental.advancedTreeshaking` (TS, validator, `bindingify-input-options.ts`) →
`BindingExperimentalOptions::advanced_treeshaking` → `ExperimentalOptions::advanced_treeshaking`,
read through `is_advanced_treeshaking_enabled()` (`unwrap_or(false)`). `prepare_build_context`
sets it to `false` in dev mode. `include_statements` creates the analysis only when
`treeshake` is on, the option is on, and dev mode is off. The schema in
`crates/rolldown_testing/_config.schema.json` lists the option for fixtures.

`treeshake.propertyReadSideEffects` has the values `true` (the default), `'always'`, and `false`
(see design.md). The path: `module-side-effects.ts` and the validator →
`BindingPropertyReadSideEffects` → `PropertyReadSideEffects::{True, Always, False}`. The Rust
deserializer also takes the strings `"true"`, `"always"`, and `"false"`, which the fixtures use.
`FlatOptions::PropertyReadSideEffects` and the oxc options get the same value for `True` and
`Always`, so only `Env::property_reads_always` tells them apart.

`treeshake.tryCatchDeoptimization` (default `true`): `module-side-effects.ts` and the validator →
`BindingTreeshake::try_catch_deoptimization` → `InnerOptions::try_catch_deoptimization`, read
through `TreeshakeOptions::try_catch_deoptimization()`. The Rust deserializer of the fixtures takes
a boolean. Only `Env::try_catch_deoptimization` reads it: `Env::is_catching_try` is false for
every `try` statement when it is off, and `is_arg_caught` returns false.

## Inputs and facts

`Env::new` builds `ModuleFacts` for each analyzed module (see design.md for the conditions):

- `decls`: each top-level binding with its statement, kind (`var`, `let`, `const`, function,
  class, `export default` expression, other) and initializer. `unique` is false when the binding
  has more than one declaration.
- `hoisted_fns`: the function that a top-level function declaration statement declares.
- `holders`: the bindings of a top-level `let`, `const`, or class declaration that runs no code
  (`collect::creates_only`, `collect::class_creates_only`). Each function in such a statement runs
  only through a read of one of its bindings. A computed key of a class or an object literal
  converts with no code when it is a literal, or when it reads a top-level `const` of an earlier
  statement with a primitive literal value (`primitive_consts`, `is_primitive_literal`; case
  `8582-effect`, `get [FiberTypeId]()`). `LocalTdz` does not know the values of local bindings, so
  it keeps the rule for literal keys. A class that is not a holder is always safe: its statement
  reaches all the code of the class.
- `fn_first_reached`: for each top-level function and holder binding, the first top-level
  statement that refers to it, directly or through the code of other top-level functions and
  holders. Hoisted declarations, holder declarations, and import or export lists reach nothing.
  `is_init_safe` uses it for a read in a function of a hoisted declaration or of a holder
  declaration.
- `in_cycle`: the module is in a static-import cycle (a self-import counts).
- `cycle_reaches_known`: the analysis covers each module of the cycle and none of them has a
  direct `eval`. Then `Env::cycle_first_reached` has the entries of the cycle.

`Env::cycle_first_reached` (`compute_cycle_reaches`, `compute_cycle_first_reached`) gives, for
each top-level function and holder binding of a module in such a cycle, the first top-level
statement of each module of the cycle that refers to it. `CycleRefs` resolves a reference to its
canonical binding, so the reach crosses modules. A reference to a namespace object reaches each
binding in `resolved_exports` of its module. The references in the code of each function are
collected one time and reused for each module of the cycle.

`is_init_safe` uses the cycle reaches for a read in a hoisted or held function of a module in a
cycle (`is_cycle_reached_after`). A statement of the owner must come after the declaration. A
statement of another module needs an owner outside the cycle with a lower `exec_order` than that
module. A function that no statement of the cycle reaches runs after the cycle finished, so the
owner must be in the same cycle or run before the reader. For another module, a function that a
statement creates needs only an owner outside the cycle that runs first
(`is_other_module_init_safe`, which `is_foreign_init_safe` also uses).

A wrapped ES module runs when its initializer is called. `is_other_module_init_safe`
therefore rejects cross-module value propagation from a wrapped owner regardless of
`exec_order`. Inside a wrapped cycle, a `require()` result can expose a hoisted function,
an arrow function or an object method before a later local declaration runs. Ordinary
property demand still propagates.
For a call on a stable `const` object, `wrapped_method_ignores_this` checks the initialized
receiver because an earlier access would throw before invoking the method. The walker
keeps the call and treats its arguments and result as escaping. The `wrapped_esm` and
`wrapped_esm_cycle` fixtures cover both paths.

`Env` also holds `property_reads_always` and `gated_writes`: with
`propertyWriteSideEffects: false`, the statements of analyzed modules that the engine includes
only with the binding that they reference.

`State` (`facts.rs`) holds the facts. Each fact only grows, and each change increases
`generation`. For a fact with an owner, `changed_modules` records that module. A "local" is a
binding inside a function, keyed by its own `SymbolRef`. A top-level binding is keyed by its
canonical ref.

| Fact                                                  | Key                   | Set by                                                                                                                                    | Used by                                                           |
| ----------------------------------------------------- | --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| `BindingFacts::demand`                                | binding               | `use_ident` and `add_demand_to` in the walker; `on_symbol_included` without `AnalyzedReference` (`whole`)                                 | `Walker::binding_demand`, `walk_namespace`, every escape check    |
| `BindingFacts::reassigned`                            | binding               | writes in walked code and in effect checks, `on_direct_eval`                                                                              | `binding_value`, `local_value`, `binding_demand`                  |
| `BindingFacts::included`                              | canonical `SymbolRef` | `on_symbol_included`                                                                                                                      | write and `delete` effects                                        |
| `EntityFacts::escaped`                                | module and node id    | a walk with `whole`, `EscapeVisitor`, a class method in `walk_class`, a deopt with an unknown key or `__proto__`, a callback of a builtin | `is_object_escaped`, `is_array_escaped`, `is_fn_escaped`, classes |
| `EntityFacts::demand`                                 | module and node id    | each walk of the literal                                                                                                                  | writes and `delete`s of a literal without a holder                |
| `EntityFacts::deopted_keys`, `all_keys_deopted`       | module and node id    | the write deopts                                                                                                                          | values, `walk_object`, accessor checks                            |
| `EntityFacts::deleted_keys`                           | module and node id    | `deopt_member_delete`                                                                                                                     | `is_key_deleted`: a read can reach the prototype                  |
| `EntityFacts::frozen`                                 | module and node id    | `freeze_effects`, for an object or array literal, a function, or a class                                                                  | write and `delete` effects                                        |
| `EntityFacts::new_elements`                           | module and node id    | a write or a builtin that stores a value that the analysis does not know, or a hole                                                       | `is_array_values_known`                                           |
| `element_writes`                                      | module and node id    | `add_element_write`: a write or a builtin that stores known values (`State::element_values`)                                              | `each_element`                                                    |
| `calls`                                               | function              | `record_args`, for each call or `new` that included code or an effect check reaches                                                       | `arg_join`, `deopt_args`                                          |
| `return_demands`                                      | function              | `walk_call`: the demand on the call                                                                                                       | `Walker::return_demand`                                           |
| `arg_deopts`                                          | function              | `deopt_args`: the position, the path, and the `DeoptKind` of a write through a parameter                                                  | `record_args`, so a later call gets the deopt                     |
| `params`, `local_inits`, `local_fns`, `local_classes` | local                 | `register_params`, `register_local_decl`, `register_local_fns`                                                                            | `local_value`, `deopt_local`                                      |
| `used_locals`                                         | module and `SymbolId` | reads of locals and parameters in the walker, `on_direct_eval`                                                                            | `is_param_unused`, `is_pattern_read`                              |
| `live_evals`                                          | module                | `on_direct_eval`                                                                                                                          | `stmt_has_effects` keeps each declaration                         |
| `caught_fns`                                          | function              | `walk_arg`, for a function that a catching `try` block can call through a parameter                                                       | `walk_function` sets `catching`                                   |
| `all_objects_deopted`                                 | the build             | a deopt chain deeper than `MAX_DEPTH`                                                                                                     | every escape check                                                |

A new call can change the values of parameters and returns, so `record_call` clears
`param_values`, `return_values`, `call_effects`, and `construct_effects`. Calls are append-only.
Within a pass, `arg_joins` keeps the number of calls already joined and the resulting value for
each function and parameter index. This lets `arg_join` extend the prefix in call order even
when each new call writes to a different object. Rescanning the prefix on every write would
make alternating `record(holder.a)` and `record({})` quadratic.

Evaluating an argument can append calls, so `arg_join` takes the call count before it starts.
It stops early only at `Unknown(Truth::Any)`. Both `Unknown(Truthy)` and `Unknown(Falsy)` can
still lose their truth value. Giving up at a fixed number of calls can keep a dead branch
and permanently include its dynamic entry. A deferred evaluation cannot seed a prefix.
A failed assumption about a reduce accumulator clears both the summaries and the prefixes.

Earlier arguments can change within the pass. A fact change forces another pass, and
`begin_pass` clears all summaries and prefixes. The last full pass sees every argument with
the final facts. It must also revisit writes. In `issues/12385`, the same call to
`set(choice.first ? a : other)` reaches a second object after a write to `choice.first`.
The call site alone cannot tell us whether we have followed the write to every target.

`arg_deopts` keeps each parameter write across passes so that `record_args` can apply it to
calls discovered later. `applied_arg_deopts` tracks which writes `deopt_args` has followed
in the current pass, keyed by function and position in the append-only set of writes.
A wildcard covers narrower paths and still gets its own visit each pass. Only a new path
or a change to the target's facts requires another pass.

`syntax` caches results that only depend on the AST (`uses_this`, `uses_arguments`,
`class_opaque`, `caught_params`, `local_tdz` for each top-level statement, and `methods` for each
module), for the whole build.

`PathTree` is the demand type. `whole` covers every path. `children` holds the demanded keys.
`every_key` says that code reads each own key but uses no value at a key that `children` does not
name. A rest element of an object pattern that no code reads gives it, so `walk_object` keeps each
getter, and a data property can still go. `merge_capped` merges a demand into a stored tree (of a
binding, an entity, or the returns of a function) and caps the result: at most `MAX_PATH_DEPTH`
(8) levels, and, after a demand with more than one key on a level, at most `MAX_PATH_WIDTH` (4096)
nodes on each level below the top level (design.md principle 9). A single path, such as the demand
of a member read, gets only the depth cap, so its merge does not visit the whole tree.

## The three evaluators

All three are methods of `Analyzer { env, state }`. `Site` says where code runs: the module, the
top-level statement, and whether the code is in a function body.

- **Values** (`value.rs`): `value(expr, site)` gives a literal, `Prim` (a primitive with an
  unknown value, never a symbol or a BigInt), a symbol, an object literal (`ObjValue`), an array
  literal (`ArrValue`), a regular expression literal (`RegExpValue`), a function (`FnValue`), a
  class (`ClassValue`), a namespace of an analyzed module, or `Unknown`. A join of two primitives
  is `Prim`. `Unknown` and `Prim` carry a `Truth` (`Any`, `Truthy`, or `Falsy`), and a join keeps
  the truth that all its values share (`join_value`, read by `Value::truthy`). `unary_value`,
  `binary_value`, `logical_value`, and `conditional_value` fold the operators on literals
  (`number_op`, `exponent`, `to_int32`), and an operator on primitives gives `Prim`. An
  identifier has the value of its initializer only when the binding is unique, not reassigned,
  and init safe at the site (`Env::is_init_safe`). `holder` is the top-level binding whose
  initializer contains a literal.
  Only a literal with a holder runs one time, so only such literals have an identity for `===`
  and for merging values.
- **Effects** (`effects.rs`): `stmt_effects` and `expr_effects` with a `Cx`. `Cx::removal` asks
  whether code can go. `Cx::this` is the value of `this` in the checked code. `invoke_effects`
  asks whether a call or a `new` has effects outside the call: there, a write to a `var` or a
  parameter of the callee is not visible, and a recursive call assumes no effects
  (`used_assumption` keeps such a result out of the cache). Code that the checker does not model
  goes to oxc's `may_have_side_effects` through `OxcCtx`.
- **Walk** (`walk.rs`): `Walker::walk_top` visits the included parts of one top-level statement
  with a demand. It records reads, writes, calls, and escapes as facts. It removes object
  properties that are not demanded and have no effect, arguments for unused parameters, nested
  statements with no effect, nested `let` and `const` declarations that no included code uses
  (`is_decl_unused`), nested function declarations in strict code that no included code uses
  (`is_fn_decl_unused`, S4), and the dead parts of `if`, `?:`, `&&`, `||`, and `??`. `fold_bool`
  folds a comparison, a `!`, or `'k' in ns` with a known boolean value and no effects to the
  boolean, also in a value position. A numeric operand in `!0` or `!1` has no references
  to remove, so the walker keeps the compact spelling. Each removal goes into `excluded` (for the reference
  filter) and into `rewrites` (for the finalizer). `walk_class` makes each method, getter,
  setter, and constructor of a class escape, and then walks its body with `walk_function` (S3).
  So `arg_join` and `return_demand` treat it like a function that unknown code calls.
  `EscapeVisitor` visits the other parts of a class: decorators, parameter decorators, computed
  keys, `extends`, fields, static blocks, and `accessor` properties.
- **Discarded results.** `walk_discarded` handles expression statements and initializers
  of unused, uniquely declared module bindings. An empty demand alone is insufficient
  because a condition still tests the truth value. An unused conditional can reduce to
  its test or a short-circuit expression. If only the arguments of `new` have effects,
  they run in order, including in a write to an unused class like `Tree.empty = new Tree(x.y)`.
  A spread still needs its iterator, so the construction stays. An anonymous class used
  only for its heritage keeps the class creation and `extends` but can lose the body.
  Later uses of a binding cause a new walk and can restore all of these references.

## What the analysis models

- **Calls and parameters** (G1, G2). `walk_call` and the effect checks record each call of a known
  function (`record_args`). `param_value` joins the arguments at the index over the records
  (`arg_join`). The join is unknown when the function escaped (`is_fn_escaped`: an entity escape,
  or a demand on the holder that is `whole` or has `apply`, `arguments`, `bind`, `call`, or
  `caller`), reads
  `arguments`, or has a spread argument at or before the index. A rest parameter and a parameter
  with a default are unknown. The walker gives each argument the demand of its parameter
  (`param_demand`). `deopt_args` applies a parameter write to each existing call. A value
  evaluation can record a call during a deopt, so `record_args` applies the known deopts to
  the new call with no frames, with the kind of each deopt, and with no element values.
- **Locals and closures** (G3, N2, R1). A function declaration in a function has a value
  (`register_local_fns`). A class declaration in a function has a `ClassValue` without a holder,
  because it can run more than once (`local_classes`), at a read that `LocalTdz::is_read_safe`
  accepts. A `const` or a `let` with an initializer, and a `var` that `LocalTdz` tracks, has the
  value of the initializer at a read that `is_read_safe` accepts (design.md principle 8).
  `LocalTdz::collect` records, for one top-level statement, the end of each declarator and class
  declaration, the start of each reference, the start of each function, and the binding that
  holds each function (`held`, from `creates_only` and the `HeldFns` visitor). A `var` counts only
  directly in a function body (`visit_function_body`) and with no other declaration. It leaves out
  a declaration directly in a `case` clause. `runs_after` walks the scopes from the read to the
  declaration: a `with` scope fails, and the outermost function between them must start after the
  declarator, or, for a function declaration or a held function, each reference to its binding
  from outside it must pass the same check. `local_inits` also lets a write through a local alias
  deopt the initializer, and `deopt_local` applies a write to a local class with `deopt_class`.
  The walker walks a local class declaration with `walk_class_decl`, so the demand on its binding
  goes to the class entity.
- **Returns** (T1, T2). `return_value` merges the values of all `return` statements, and adds
  `undefined` when the body can end without one. Async functions and generators are unknown. A
  write below a returned value deopts each returned expression (`deopt_returns`).
- **Patterns** (G4). `pattern_demand` demands the keys of an object pattern. An array pattern
  demands `whole`, because the iterator protocol can read anything. In a declaration, an array
  pattern of an array literal without a rest element that code reads demands `length` and its
  indexes (`init_demand`). `pattern_effects` checks the iteration with `iterate_effects`: a
  string, and an array literal that did not escape, iterate with the builtin iterator. An element
  gets the value at its index of an array literal, and the element of another value is unknown. A
  rest element that code reads demands `whole`, and one that no code reads sets `every_key`.
  `pattern_effects` checks the getters that a pattern runs, and `pattern_binding_value` follows
  the keys of a pattern.
- **Getters and setters** (G5, G6). `own_slot` finds the own property of a key. The last
  definition wins, and a data property between a getter and a setter of one key splits them. A
  getter that does not read `this` has its return value. A read runs the getter and a write runs
  the setter, so their effects are the effects of the call. The walker escapes each accessor
  function, because the analysis does not record its calls. A write below a getter value deopts
  what the getter returns.
- **Prototypes** (G7). `proto_of` reads `__proto__: value` of an object literal. A missing key
  follows a known prototype. On the default prototype, a missing key is unknown, apart from an
  array index (design.md principle 11). A write of a missing key on the default prototype adds an
  own property (`proto_write_effects`), because the contract excludes a setter or a read-only
  property on a builtin prototype, like in rollup. A `delete` makes later reads of the key reach
  the prototype (`deleted_keys`).
- **Arrays** (G8, G9, N3, N5). An array literal has indexes, holes, and `length`, and a spread
  element makes the later indexes unknown. `deopt_array` applies a write of an index to the
  index, and to `length` when the index is past the end or the literal has a spread. A write of
  `length` deopts every key, and a write of another key deopts the key. `new_elements` says that
  a write or a builtin stored a value. A method that only moves or removes elements
  (`ARRAY_REORDER_METHODS`, and `splice` with two arguments at most) goes through
  `deopt_array_reorder`, which sets no `new_elements`. So the join of the elements stays known
  (`is_array_values_known`), but the value at each index does not. A write of a known value to an
  index (`deopt_member_assign`), and `push`, `unshift`, `splice`, and `fill` (`deopt_array_store`),
  set `State::element_values` during the deopt, so `add_element_write` records the values in
  `element_writes` and sets no `new_elements` (R5). A write past the end also records a hole.
  `each_element` gives the literal elements, the elements of a spread of a known array or a
  string, and the recorded values. `builtins.rs` models the read methods, the callback methods,
  `join`, `concat`, `flat` (any depth, `elements_flattenable`), `flatMap`, `reduce`,
  `reduceRight`, `sort`, and the methods that change the array. `concat` also takes an object
  literal that is not spreadable. A method key or `constructor` that a write set makes the call
  unknown (`is_array_key_written`).
- **Callbacks of builtins** (N6). A callback gets a call record with `CallArgs::Each`, `Reduce`,
  or `Compare`, so its parameters have values: the join of the elements, `Prim` for the index,
  and the array. `accumulator_value` gives `Prim` for the accumulator of a reducer when each call
  record gives a primitive start value (R6) and the callback, with `Prim` assumed for the
  parameter, returns a primitive. A default on the accumulator is allowed: `param_value` uses the
  default only when the value can be `undefined`. When the callback does not return a primitive,
  `clear_caches` drops the results that the assumption gave. The
  walker still makes the callback of a kept call escape, because the builtin calls it in ways
  that the analysis does not follow.
- **Other builtins** (G10, G16, N7, N8, N9, N11, R7–R13). `builtin_call_effects` handles strings,
  numbers, booleans, regular expressions, `Object.prototype` methods of an object literal that does
  not define them, `Symbol()`, `Symbol.for`, `Object.freeze`, `Object.defineProperty`,
  `Object.defineProperties`, `Object.values`, and `Object.entries`. The tables `ARRAY_READ_METHODS`,
  `STRING_METHODS`, `OBJECT_METHODS`, and `REGEXP_METHODS` give the arity of each method: only the
  arguments below the arity convert, so they must be primitive (`primitive_args_in`), and the others
  need only no effect of their own (R10). `integer_arg` gives `ToIntegerOrInfinity` of a literal
  (`StringToNumber` for a string), which `string_method_ok` and `number_method_ok` check against the
  range that does not throw (R11). `string_method_ok` checks `repeat`, `padStart`, and `padEnd`
  against `MAX_STRING_LENGTH`, `normalize` against the four forms, `match`, `matchAll`, and `search`
  against a pattern string that compiles (`is_pattern`, with oxc's `LiteralParser`) or a regular
  expression that did not escape (R9), and the locale methods against `locales_ok` and
  `collator_options_ok` (R8): `is_language_tag` (UTS 35 without the `t` extension,
  `is_unicode_extension`), a list of such tags, and the `COLLATOR_OPTIONS` of `Intl.Collator`.
  `conversion_effects` and `object_conversion_effects` model `OrdinaryToPrimitive` of an object
  literal that did not escape for `sort`, `join`, and a comparator result (R7). `own_values_effects`
  gives the getters of an object literal for `Object.values` and `Object.entries`, and accepts a
  function or a regular expression that did not escape (R12). `builtin_new_effects` decides each
  `new` of a global `ArrayBuffer` or typed array with `new_buffer` (R13): `ToIndex` of a length up
  to `MAX_BUFFER_LENGTH` (1 MiB), a buffer with an offset and a length that fit
  (`buffer_view_length`), a typed array with the same content type, an array literal of primitives,
  or an array-like object literal (`array_like_length`). The constructor ignores the other arguments
  of a non-object first argument. A BigInt typed array takes no array or array-like object.
  `unused_array_store` recognizes numeric writes to an unread typed array created with
  a numeric length. A buffer argument could share memory, and a BigInt array can reject
  the conversion. `initializes_unused_array` also checks loops with a fresh `let` counter,
  integer bounds, a unit increment and only these stores. An increment must make progress
  all the way through the upper bound. `new Set(Object.values(o))` iterates a fresh array
  without converting its elements. The argument check still accounts for getters of `o`.
  `Value::Symbol` is a primitive key, and a key of unknown identity.
- **Regular expressions** (N10). A `RegExpValue` has entity facts. A write to it, and each place
  that the walker does not model, makes it escape. `exec` and `test` with primitive arguments
  have an effect only when the expression has the `g` or `y` flag and included code can read the
  object (`regexp_write_effects`): it escaped, its holder is included, or a walk demanded a key of
  a literal without a holder.
- **`Object.freeze`** (G10, N9, R12, #11411). `freeze_effects` marks the literal `frozen`. Then a
  write or a `delete` of it throws, so it has an effect. The call has an effect only when the object
  is included. A new array, function, or regular expression literal in the argument has no other
  reference, so the call has no effect. An array literal that did not escape and has a top-level
  holder gets the rule of an object literal, and `array_write_effects` makes each write and each
  changing method of a frozen array an effect. The call does not make the array escape, so only the
  `frozen` fact keeps a later `push` (`LIVE_frozen_push` in `builtin_calls_preserved`). Of a
  function or a class that did not escape, the call marks it `frozen` and has an effect only when
  included code reads its binding (`is_holder_read`). A write to a frozen function or class has an
  effect, so the write keeps the binding, and then the call stays.
- **Methods of `Object`** (#11411). `object_method` finds the method of a call: `Object.m` on the
  global `Object`, or a binding of it. `ident_init` gives the initializer of a `var`, `let`, or
  `const` binding with the checks of `binding_value` and `local_init_value`: one declaration, no
  write, and a read after the initialization. The initializer must be `Object.m`, or the binding
  must be the only key of a destructuring of `Object` (`pattern_path`).
- **`Object.defineProperty`** (#11411). `define_property_effects` handles `Object.defineProperty`
  and `Object.defineProperties`. The call has no effect when the target is new or held, each key
  passes, and each descriptor passes `descriptor_object_ok`. The target is a new object literal,
  array literal, function, or class in the argument position, or a binding of `is_held_definition`.
  A class must not escape, which includes `class_opaque`. This check is a second protection, because
  a static member that freezes the class or defines a key on it is already an effect of the class
  expression. It also keeps a safe call, for example on a class with a static method that reads
  `this`. `DefineTarget` gives the keys that can throw: `length` of an array, and `prototype`,
  `arguments`, and `caller` of a function or a class. For `defineProperty`, `define_key_ok` accepts
  a BigInt literal, a literal or a symbol that is not such a key, and for an object literal also a
  `Value::Prim` and an object whose conversion has no effect (`conversion_effects`). For
  `defineProperties`, `descriptor_map_ok` needs the value of the second argument to be an object
  literal that unknown code cannot reach (`is_object_reached`) and that no write changed, with no
  spread and no getter or setter. A `__proto__` of the map does not matter, and a key must be a
  known key that is not such a key or a symbol, apart from an object literal target.
  `descriptor_object_ok` checks the value of a descriptor: an object literal that unknown code
  cannot reach, with an ordinary or `null` prototype, no spread, no visited write of one of the six
  fields, and a last definition of each field that is not a getter or a setter. A symbol key is not
  a field. `get` and `set` must be a function, a class, `undefined`, or a name of
  `CALLABLE_GLOBALS`, and a descriptor with `get` or `set` has no `value` or `writable`. Any other
  call returns `None`, so oxc decides, and it keeps the call. The walker gives the arguments of a
  kept call `whole`, so a used result keeps the descriptor values, and the descriptor escapes.
- **Held definition targets** (#11411). `is_held_definition` accepts a call that
  `collect::held_definitions` found in its module. That `VisitJs` visitor runs one time per module,
  and `SyntaxCache::held_definitions` keeps the node ids. For each statement list, one pass groups
  the expression statements that call `Object.defineProperty`, `Object.defineProperties`, or
  `Object.freeze` of the global `Object` by the binding in the first argument. Then each `let` or
  `const` binding of an object or array literal in the list looks up its group. The calls are
  accepted when the group has all the resolved references of the binding, each call comes after the
  declaration, no definition comes after a freeze, the keys are literals (`literal_key`,
  `static_key_name`) and not keys of `DefineTarget::is_restricted`, and each later definition of a
  key is valid. For each key, `Defined` keeps the fields of the last descriptor
  (`descriptor_fields`) and whether the property is configurable. A definition with no
  `configurable` field keeps the old value, and a new property is configurable only when the object
  literal has the key. A descriptor whose fields the walk does not know makes the property not
  configurable and unknown. A later definition is valid when the property is configurable, or when
  each of its fields has the same primitive literal value (`Lit::same`) in the last descriptor
  (`is_same_definition`). A map of descriptors with a key that repeats is unknown. A set finds such
  a key. `own_keys` makes the set of the keys of the literal one time for each binding. So the work
  stays linear in the number of keys. A module with a direct `eval` gets no held definitions. The
  cache holds only node ids, so `define_key_ok` and `descriptor_object_ok` still run with the values
  of the current pass. A binding with one use does not get here: the DCE of `pre_process_ecma_ast`
  puts the literal into the call. `freeze_effects` decides the freeze: it needs a top-level holder,
  so the freeze of a literal in a function stays.
- **Function properties** (G11). A function object that did not escape has data properties only,
  apart from `caller` and `arguments`, which throw (`is_fn_object_escaped`). `deopt_fn` applies a
  write to one key. A write of `X.prototype.k` goes to `prototype_owner`. A function that `new` can
  call (`is_es5_ctor`) has its own writable `prototype`, so a write to it sets a data property. The
  write has no effect when no included code uses the function, like in rollup (case `8582-effect`,
  `OnSuccessAndFailureImpl.prototype = ...`). Another function keeps the effect. An arrow function,
  an async function, and a method have no own `prototype`, so the write reaches
  `Function.prototype`. The contract excludes a setter or a read-only property there, so this is
  more than the contract needs. Rollup removes these writes. A
  generator has its own `prototype`, but `is_es5_ctor` does not accept it. A new prototype can
  bring setters to `new`. `member_write_effects` applies the deopt before it returns, so `deopt_fn`
  makes the prototype unknown (`is_proto_known`) also when the write goes. A late deopt sets
  `facts_changed`, and the next pass checks each candidate again. When code includes the function,
  the holder rule keeps the write. A write to `name`, `length`, `caller`, `arguments`, or
  `__proto__` keeps its effect.
- **Builtin objects** (#8582). `builtin_object` finds the builtin object of an expression: the
  global object, or a builtin constructor or namespace of ES2015 (`builtin_object_named`). The
  global object is `globalThis`, `window`, or `self` as a global reference, or `globalThis` of the
  global object. A builtin is a global reference, or a property of the global object with its
  name. A binding of one of these works too, through `ident_init`. In `member_read_effects`, a read
  of a key of an unknown value checks `BuiltinObject::can_read`. Like in rollup, a read of any key of the
  global object, and of a key other than `caller` and `arguments` of a builtin, runs no code
  (case `8582-effect`, `instanceOf(globalThis.RegExp, ...)` and `Array.isArray` through
  `const Array = globalThis.Array`). Another property of the global object has an unknown value,
  so a deeper read keeps the oxc rule. `pattern_effects` checks the initializer of an outer
  object pattern by the same rule, including `Object.prototype`. A namespace pattern can
  read an analyzed export after initialization. Rest elements, external exports and possible
  early reads stay conservative. Defaults, computed keys and nested patterns have their own checks.
- **Classes, constructors, and `this`** (G14). `classes.rs`. `class_slot` finds a static or an
  instance member, and `class_parent` follows `extends`. `static_member_effects` and
  `instance_member_effects` check accessors and the prototype chain. `class_effects` checks the
  definition: decorators, `extends`, computed keys, static fields, and static blocks with `this`
  as the class. `construct_effects` checks `new` of an ES5 constructor or a base class, with
  `this` as the new instance when the prototype is known. An ES5 constructor is a function
  declaration, or a function expression that is not a method, a getter, or a setter
  (`is_es5_ctor`, with `collect::method_functions`), and not async or a generator (N4).
  `run_ctor_effects` runs the default constructor of a derived class: the parent constructor with
  `this` as the new instance of the derived class, then the fields. `extends null` throws. When
  the class puts elements on the new object (`collect::installs_instance_elements`) and a
  constructor in the parent chain can return a value (`ctor_may_return_value`), the result is
  unknown: the returned object can reject new properties, or already have the private elements.
  A `return` of an object literal is an exception (R14): the object is new and extensible, so the
  fields run with an unknown `this`.
  The cache key of a construction holds the class of `this`. `class_opaque` makes a class
  escape when its static code reads `this` or `super`, it has an `accessor` property, or a class
  expression refers to its own name.
  A method that mentions the class need never run. For writes to an unused class or
  its prototype, `unused_class_property` checks the inheritance chain for accessors
  and static initializers that can expose the class. Cache the accessor names per
  class and target so a sequence of writes scans the body once. Each pass still
  checks for escape, freezing, and changes to the prototype. A symbol key can match
  any computed accessor. A configurable `Object.defineProperty` on an unobserved class
  prototype may repeat in a loop. Even when removed, it invalidates the prototype
  so the next check of `new` accounts for any newly installed setter.
- **Control flow** (G12, G13, S1). An optional read or call of a nullish value has no effect.
  The statements after a jump that always runs never run (`always_jumps`). The walker excludes
  such a statement and the dead branch of a folded `if` with `exclude_dead_stmt`, also when it
  declares a `var`. `collect::var_bindings` lists the `var` bindings of the statement, and
  `is_var_kept` keeps a binding that is in `used_locals` or reassigned, a binding of the module
  scope, and a binding with a redeclaration. The kept bindings go into
  `TreeShakingRewrites::hoisted_vars`, keyed by the excluded statement. `for_in_effects` lets a
  `for...in` over a known object with a fresh `let` or `const` binding (`is_fresh_binding`) go
  when its body does. `for_of_effects` does the same for a `for...of` loop over a value that
  `iterate_effects` accepts, when the array keeps a known shape (`is_array_shape_known`).
  Unlabeled jumps stay inside a loop when the analysis checks the whole loop.
  Interpolating a loop variable in a template runs no user code when every known
  array element is a primitive that converts without throwing.
  `register_loop_var` records the loop variable in `State::loop_vars`. Then `member_keys` gives a
  write with the variable as a computed key each element key, and `deopt_local` applies a write
  through the variable to an element at an unknown index. `for_of_demand` gives the array the
  demand `length`, and the demand of the variable at each index.
- **Annotations** (case `11221-no-side-effects-export-list`, rolldown#8582). With
  `treeshake.annotations` on, a call of a function with a `/*#__NO_SIDE_EFFECTS__*/` comment
  (`FnNode::is_no_side_effects`) has no effects. `new` of such a function has no effects when
  `is_es5_ctor` accepts it. A `/*#__PURE__*/` call or `new` has only the effects of its
  arguments, like in rollup and oxc. So does a call or `new` that matches
  `treeshake.manualPureFunctions` (`is_manual_pure`). `call_effects` and `new_effects` check this
  before the callee, so the callee does not count, also when it reads a property of an unknown
  value or runs a getter (`pure_call_callee`).
- **Spreads** (E3). `spread_effects` checks a spread of an object literal with
  `is_object_reached` and the getters of the literal. `is_object_reached` is `is_object_escaped`
  without `object_uses_this`, because a method that reads `this` cannot add a getter by itself
  (design.md, case `8582-effect-proto-spread`).
- **`try` statements** (design.md principle 13). `Env::is_catching_try` decides whether the
  block of a `try` statement is a catching `try` block: `treeshake.tryCatchDeoptimization` is on,
  and `collect::discards_throw` finds a `catch` clause or a `finally` block with a `return`, a
  `break`, or a `continue`. Such a block with code in it has an effect (`stmt_effects`). In such a block, the walker sets `catching`, and then it removes no
  code that runs: no statement, property, or argument goes, a fold that removes a test or an
  operand does not happen, and a folded `if` keeps its test. Dead branches and statements after
  a jump still go. The `catch` clause and the `finally` block are walked like other code.
- **Arguments that a catching `try` block can call** (design.md principle 13).
  `collect::caught_params` finds the parameters that a catching `try` block in a function reads.
  It compares names, also in nested functions, and a read of `arguments` in a function that is
  not an arrow counts for each parameter. `syntax.caught_params` caches the result for each
  function. `walk_call` and `walk_arguments` ask `is_arg_caught` for each argument of a known
  callee. For `new`, `ctor_args_fn` gives the function that gets the arguments: the function, the
  constructor of the class, or the constructor of a parent when the class has the default
  constructor. `walk_arg` walks such an argument with `catching`, and adds a function that the
  argument gives to `caught_fns`. `walk_function` sets `catching` for a function in `caught_fns`.
  A new entry is a fact change, so the next pass walks the function again, also when an earlier
  walk saw the function before the call.
- **Depth** (N12). At depth 0, `value` and `expr_effects` run `with_retry`. During a retry,
  `return_value` and `invoke_effects` at `DEFER_DEPTH` (48) or deeper call `defer_summary`: the
  result is pessimistic, `cut` is set, and the result does not go into a cache. Then
  `with_retry` warms each deferred summary from depth 0 (`warm`, which also warms the summaries
  that it defers) and evaluates again. A deferral of a summary that is warming is a cycle: its
  pessimistic result stays, and it sets no `cut`. `WARM_BUDGET` (64) limits the steps of one
  evaluation: each warm computation and each new try is one step, so each nested level of a long
  chain costs about two steps (R16).
- **`delete` and overwritten keys** (G17, G18). `delete_effects` applies the deopt first. A
  `delete` has no effect when the root and the holder are not included, and the object is not
  frozen and did not escape. `is_overwritten` removes a property that a later definition of the
  key replaces. When unknown code can list the keys, the property goes only when the definitions
  of the key follow it directly, because the first definition decides the key order.
- **Direct `eval`** (G15). `on_direct_eval` runs when the walker reaches a direct `eval` in
  included code. Each binding of the module becomes reassigned (apart from imports) and gets the
  demand `whole`, and `stmt_has_effects` keeps each declaration of the module.
  Both the ordinary walk and `EscapeVisitor` report direct calls. `defer_eval_imports`
  postpones the inclusion of named imports until a pass finds a live call. After
  convergence, `apply_advanced_tree_shaking` clears the eval flag on the remaining
  deferred modules so dependency and wrapping passes do not restore dead edges.
- **Gated writes** (O1). With `propertyWriteSideEffects: false`, `run_pass` first applies
  `deopt_writes` to each statement of `Env::gated_writes` that the engine did not include.

## Hooks in the inclusion engine

1. `sweep_side_effect_statements` and `drain_body_demand_stmts` call `sweep_has_effects`. A
   walked statement with no effect does not go into the worklist. It becomes a candidate, and
   each pass checks it again.
2. `handle_include_symbol` calls `on_symbol_included` after the inlined-constant bypass. Without
   `SymbolIncludeReason::AnalyzedReference`, the symbol escapes. Advanced tree shaking disables
   the symbol inclusion cache because it must see an escape even after an analyzed reference.
3. `handle_include_statement` calls `walk_new_stmt` for a walked statement. The engine follows
   only the kept entries of `referenced_symbols`, with `analyzed_reason`. That function adds
   `AnalyzedReference` only to an entry whose root symbol belongs to the module, because the link
   stage adds entries with other owners that the walk did not see. The CommonJS bailout scan
   skips the excluded import records.
4. `is_dynamic_entry_alive` treats an `import()` in an excluded part as dead, including in
   cycles. A later pass can keep the import, so `include_dynamic_entries` collects unused
   records only after inclusion settles (R15).
5. After draining pending dynamic entries and CommonJS bailouts, `run_advanced_passes` checks
   all gated writes and candidates on every pass. For included statements, `begin_pass` takes
   the set of modules whose facts changed since the previous pass. A nonempty set limits the
   walk to those modules. If the walk skipped anything, it cannot end the analysis. Once the
   set is empty, a full walk checks indirect dependencies and build-wide facts. For example,
   a write in one module can become observable when another module keeps a fallback branch
   (`issues/12385`). Only a full pass with no new facts or code can finish.
   New statements go into the worklist. For a grown statement, the engine follows the newly
   kept references and scans its import records again. The driver repeats if there are pending
   dynamic entries or CommonJS bailouts, or if `preserve_reexported_interfaces` changes `generation`.

A walked statement is a statement of an analyzed module that maps to the AST and is not an import
or a re-export: `program.body[i]` is statement info `i + 1`. Statement info 0 (the namespace
object) is a walked statement too, but it has no AST (see "The namespace statement"). The
statement infos that the link stage appends are not walked, so their references make symbols
escape.

## The reference filter

`AdvancedTreeShaking::walk` maps the excluded parts to the entries of `referenced_symbols`:

- The scanner adds one `Symbol` entry per identifier occurrence, or one `MemberExpr` entry for a
  static member chain on an imported binding, never both for one occurrence. `RefCollector` counts
  identifier references in the excluded parts (E) and in the whole statement (T). It does not
  count the root identifiers of `MemberExpr` entries (`member_roots`).
- A `Symbol` entry goes only when its owner is the module, T is more than 0, and E equals T.
  Other entries are ones that the link stage added (for example namespace objects and runtime
  symbols), and they stay.
- A `MemberExpr` entry goes when its node id is in an excluded part.
- An import record goes when all of its import nodes are in excluded parts.

The kept masks are the union over all walks of a statement, because the engine already followed
an entry that an earlier walk kept. The excluded records, excluded import nodes, and rewrites come
from the latest walk. Facts only grow, so the exclusions only shrink from pass to pass, and the
union is the same as the latest walk.

## The namespace statement

Statement info 0 of a module creates its namespace object, with a getter for each export. Its
references are `__exportAll`, the `symbol_ref` of each export of `canonical_exports(false)`,
`__reExport`, and the namespace refs of the external modules of `export *`
(`create_exports_for_ecma_modules.rs`). `walk_namespace` gives its kept mask from the demand on
`namespace_object_ref`:

- With `whole`, `every_key` (a rest element runs each getter), or `all_objects_deopted`, every
  entry stays. Every entry also stays when the namespace object has no binding.
  `on_symbol_included` gives it a binding before the engine includes statement info 0, so this
  case is a guard. For example, the HMR registration of dev mode includes the statement directly,
  but the analysis does not run in dev mode.
- Otherwise an export entry stays only when the demand names one of the names of the export (one
  binding can have more than one name). The other entries stay.

`add_demand_to` gives the demand at a key of a namespace object to the export
(`Env::namespace_export`). So a kept export of the module gets `AnalyzedReference` and keeps only
the paths that code reads below it. A kept export of another module (a re-export) gets no
`AnalyzedReference` (`analyzed_reason`), so it escapes. Each walk recomputes the mask, and
`grown` has an export when a later read names its key or the namespace object escapes.

Code that the analysis does not see includes the namespace object for another reason: an export
of an entry (`export * as ns`), a module that the analysis does not cover, or CommonJS interop.
Then `on_symbol_included` gives it `whole` before the engine includes statement info 0. When the
namespace object gets `whole` after a walk, `add_demand` changes a fact, so the next pass keeps
every export. An `import()` does not need the mask: its dynamic entry includes each export that
the `import()` can read as an entry export.

`apply_advanced_tree_shaking` removes a dropped entry of statement info 0 only when its symbol is
not in `used_symbol_refs_builder` and is not a namespace object:

- The finalizer emits a getter for each export in `retained_export_symbols`, also for an export
  that the statement does not keep. `compute_retained_export_symbols` takes the same symbols from
  `used_symbol_refs`. So the entry of an export that other code includes stays, and the chunk of
  the namespace object imports the export (`namespace_alias_chunks_preserved`: an `export *`
  includes the export).
- A namespace object answers to `namespace_included`, which the generate stage decides. So its
  entry always stays.
- A removed entry does not link the module of the namespace object to the module of the export.
  `patch_module_dependencies` and the cross-chunk links follow each reference of an included
  statement. So an entry that stays can make an extra shared chunk for the module of the export,
  and a chunk import (`namespace_alias_chunks`).

With no getter, the finalizer emits an object without `__exportAll`, which has the same shape as
the object of `__exportAll`.

## Output

`finish` returns `AdvancedOutput`. `apply_advanced_tree_shaking` runs after the inclusion and:

- removes the dropped entries from `referenced_symbols` and the excluded records from
  `import_records`, so the generate stage sees only what the output contains (the namespace
  statement keeps some dropped entries, see "The namespace statement");
- stores the merged `TreeShakingRewrites` of each module in `LinkingMetadata`;
- marks each excluded dynamic import `ImportRecordMeta::DeadDynamicImport`.

The finalizer applies the edits before it visits the children of a node, in `visit_statements`
(`remove_tree_shaken_statements`), `visit_statement` (`fold_if_statement`), and `visit_expression`
(`apply_tree_shaking_expr_rewrites`). `remove_unused_top_level_stmt` runs first, so the
statement indexes of the program body are not affected. A removed argument before a retained
one becomes `0`. Only its position matters because the callee cannot observe the value
through its parameters or `arguments`. Synthetic nodes have
`NodeId::DUMMY` and never match an edit.

A dead statement with `hoisted_vars` becomes `var a, b;` (`hoisted_var_declaration`). The
bindings keep their symbols, so `visit_binding_identifier` renames them. `fold_if_statement` puts
the declaration in the place of the dead branch:

- With `keep_test`, the declaration is the new alternate or consequent.
- With no live branch, the declaration replaces the `if` statement.
- With a live branch, a new block holds the declaration and the live branch. The live branch
  stays a statement of its own, so a `let` in it cannot clash with the `var`. A function
  declaration as the live branch gets a block of its own (Annex B).

With `keep_test`, the `if` statement stays, and the finalizer can fold it two times
(`visit_statements`, then `visit_statement`). So a dead branch with `NodeId::DUMMY` means that the
fold is done.

## Invariants

- **A `false` from the effect checker visited every write.** It applied the deopt of each write
  that the code can run, because the code goes and the walker never sees it. A `true` can stop
  early: the code stays, so the walker visits it in this pass or in a later one.
- **A `false` from the effect checker means that the code cannot throw**, apart from code that
  oxc treats as pure. The walker never removes such code from a catching `try` block, or from an
  argument or a function that such a block can call through a parameter (design.md principle 13).
- **A deeper write deopts every object that the written value can be.** `deopt_path` follows
  bindings, locals, parameters (through `arg_deopts`), object and array literals, prototypes,
  getters and calls (`deopt_returns`), class members, and conditional and logical operands. A
  value that it cannot follow escaped where it came from. A deopt at a namespace object with the
  path `[None]` deopts each export with `[None]`. The walk collects consecutive member
  keys from the outside in and reverses them before appending the path of the write.
  This keeps key order and reserves recursion depth for following aliases and calls.
- **A deopt that comes back widens.** `State::active_deopts` holds a frame (`DeoptNode`, path,
  `DeoptKind`) for each binding, parameter position, and function returns that a deopt is in.
  `widen_deopt` stops a deopt that a frame covers, and it turns a path `K + P` that comes back to
  a frame with `P` into `K + [None]` (design.md principle 9). `add_arg_deopt` also skips a path
  below a known `E + [None]`. The widening is sound because the walker gives `whole` to each
  property of an escaped object literal, array literal, or class.
- **The walker gives `whole` to each value that it does not follow**: arguments of unknown
  callees, arguments after a spread, thrown values, values that unknown code can see, the right
  side of an assignment, spread arguments, template parts, and the parts of a class other than
  the method bodies (through `EscapeVisitor`).
- **A method call keeps the receiver whole** when the callee reads `this` or `super`, or is not
  known. `collect::function_uses_this` also looks into arrow functions and classes in the
  function, because `extends` and computed keys read the outer `this`.
- **A removed statement keeps the `var` bindings that included code can use.** Included code
  reads or writes a local binding only through `use_ident`, which adds it to `used_locals` or
  marks it reassigned. Both are fact changes, so in the last pass `is_var_kept` sees each use.
  `is_decl_unused` and `is_fn_decl_unused` read the same facts. The facts only grow, so such a
  removal can only stop in a later pass, never start, as the reference filter needs.
- **A written property stays.** A write adds the demand `prefixed(key, empty)` on its object, so
  a setter or a getter-only property at the key stays.
- **A key name is the name that JavaScript gives.** oxc's `static_name` formats a number with
  Rust's rules, so `number_key` gives a name only to an integer below 1e15, where the two agree.
  Other numeric keys and BigInt keys are unknown keys.

## Testing

- Fixtures: `crates/rolldown/tests/rolldown/tree_shaking/advanced_treeshaking/`. Each fixture
  turns the option on. `_test.mjs` checks the runtime behavior, and checks that no `DEAD_` marker
  is in `dist/*.js` where the code must go. The fixtures cover the 13 gaps, the chain, the
  dilemma, and the preserved semantics (live bindings, TDZ, cycles, escapes, setters, getters and
  `__proto__` on functions, `this`, `in` with a proxy prototype, object identity, numeric keys,
  effects in arguments and properties). Each supplement group, each group of the further
  comparison (N1–N12), each group of the third comparison (R1–R16, O2), and each rule for the
  cases of the treeshake-test repository has a removal fixture and a `_preserved` fixture, for
  example `arrays` and `arrays_preserved`, or `closures_before_init` and
  `closures_before_init_preserved`. Each svelte gap (S1–S4) has a pair too, for example
  `unused_nested_functions` and `unused_nested_functions_preserved`. The namespace statement has
  the pairs `namespace_alias` and `namespace_alias_preserved` (#11465), and
  `namespace_alias_chunks` and `namespace_alias_chunks_preserved` (the dropped entries).
  `Object.defineProperty` has the pairs `object_define_property` and
  `object_define_property_preserved` (#11411), and `object_define_property_held` and
  `object_define_property_held_preserved` (held targets). Principle 13 has three pairs: `try_catch`
  for catching `try` blocks, `try_catch_callbacks` for the arguments that such a block can call, and
  `try_catch_deoptimization_false` for the option. A `_preserved` fixture checks the exact log of
  its `LIVE_` markers.
- A marker of a removal fixture must be in code that the option-off build keeps, so that the
  fixture checks the analysis. The DCE of the scan stage already removes some code, for example
  a call of a function that only returns its argument.
- A `_preserved` fixture puts code that must throw in a callback of `attempt(name, run)`. The
  helper calls the callback through an alias (`const call = run`), which principle 13 does not
  follow, so the walk of the callback checks the rule of the fixture. Code directly in a
  catching `try` block always stays, so such code checks only principle 13.
  `try_catch_callbacks` fails when principle 13 starts to follow aliases.
- Soundness: set the default to `unwrap_or(true)` in `is_advanced_treeshaking_enabled`, run
  `INSTA_FORCE_PASS=1 INSTA_UPDATE=no cargo test -p rolldown --test integration --no-fail-fast -- --skip test262`,
  and set the default back to `false`. Every runtime test of every fixture must pass. Result on
  2026-11-04, after the namespace statement walk: 2380 passed, 0 failed, 68 ignored.
- The rollup comparison: the 177 cases of the RFC supplement, the 265 cases of the further
  comparison, and the 215 cases of the third comparison, against `rollup@4.64.0` and the saved
  verdicts of `rollup@4.62.4`. Result on 2026-10-23: 0 gaps, and 0 gaps with `minify: true`, in
  all three suites. The 177 cases have no runtime difference. The 265 cases have 9 runtime
  differences in 4 control cases, and the build before the further comparison has the same 9. The
  215 cases have 20 runtime differences in 14 cases. In 11 cases, only the rollup output differs.
  In 3 TDZ cases, every rolldown build differs, also with the option off (see the TDZ item in
  "Known limitations" of design.md). On 2026-11-03, after the svelte gaps (S1–S4), and on
  2026-11-04, after the namespace statement walk, the three suites give the same result: 0 gaps
  and the same runtime differences.

## Related

- [design.md](./design.md) — the principles and trade-offs behind this
- `../linking/reference-needed-symbols/implementation.md` — the references that the link stage
  adds to statements
- `../linking/module-execution-order/implementation.md` — `exec_order`, which `is_init_safe` uses
