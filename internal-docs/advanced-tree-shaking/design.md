# Advanced Tree Shaking — Design & Principles

## Summary

`experimental.advancedTreeshaking` (default `false`) adds a path-keyed analysis to the inclusion
step of the link stage. The top-level statement stays the unit that the inclusion engine includes.
For each included statement of an analyzed module, the analysis decides which parts of it the
output keeps: object properties, call arguments, branches, and statements in function bodies and
blocks. It also stops the side-effect sweep from including a statement that has no effect under
its facts.

The option closes the 13 gaps of the RFC (H1–H3, E1–E4, T1–T3, W1–W3), which were measured
against `rollup@4.62.4`. It also closes the 74 cases of the RFC supplement of 2026-10-22 (groups
G1–G18 and O1), the cases of the further comparison of 2026-10-23 (groups N1–N12), and the 89
cases of the third comparison of 2026-10-23 (groups R1–R16 and O2). These were measured against
`rollup@4.62.4` and `rollup@4.64.0`. It also closes the 4 gaps of the analysis in the cases of the
treeshake-test repository of 2026-10-23, which were measured against `rollup@4.64.12`.

The contract:

- **Option off:** no change. The engine creates no analysis, and every new branch in the engine
  checks `IncludeContext::advanced` first.
- **Option on:** the output contains a subset of the code of the option-off output. The only new
  code is a folded form: `true` or `false` for `'k' in ns`, a comparison, or a `!`, the live
  branch of an `if`, a `?:`, or a `&&`/`||`/`??`, an empty statement for an `if` with no live
  branch, and `0` for a removed argument before a retained one. When a result is unused,
  the output may contain only the tests or arguments that still have effects.
- **Behavior stays the same:** evaluation order, effects, getters and setters that run, thrown
  errors (TDZ errors too), and live bindings. `moduleSideEffects`, `annotations`, and
  `manualPureFunctions` keep their meanings and still win.
- **One assumption, like rollup:** no code replaces a builtin method or adds an array index to a
  builtin prototype. No code replaces a builtin object or defines a getter with an effect on the
  global object or on a builtin object (principle 11). No code adds a well-known symbol that a
  builtin reads (`Symbol.iterator`, `Symbol.toPrimitive`, `Symbol.isConcatSpreadable`,
  `Symbol.toStringTag`), an option name of `Intl`, or a field of a property descriptor to
  `Object.prototype`. Code can add other keys to a builtin prototype, so a read of a key that an
  object literal does not define is unknown (see principle 11). Like in rollup, such a key is not a
  setter or a read-only property, so a write of a key that a new object, array, function, or class
  does not own adds an own property.

The machinery is in [implementation.md](./implementation.md).

## Design principles

1. **One engine.** The analysis is a part of the worklist engine in `include_statements.rs`, not
   a second tree shaker. The engine still resolves symbols, follows member expressions into
   namespaces, does the CommonJS bailout, includes dynamic entries and namespace objects, and
   feeds the generate stage. The analysis only removes: it vetoes a sweep inclusion, and it
   excludes parts of included statements with the references and import records in them. So the
   generate stage needs no change, and a build with the option off runs no new code.
2. **Before chunking.** W3 decides the placement. A fact in one chunk (nothing writes
   `custom_render`) must fold a branch in another chunk. The minifier runs per chunk, so it
   cannot do this. The chain example of the RFC shows that a dimension left to the minifier stops
   the other dimensions, because its results never go back into the fixpoint.
3. **An optimistic fixpoint, like rollup.** The analysis first assumes that nothing is included,
   read, written, called, or escaped. It gives up an assumption only when code that it must keep
   breaks the assumption. A pessimistic analysis cannot prove W2: each of the mutually guarded
   `if` statements keeps the other alive. Facts only grow, so the fixpoint ends. Intermediate
   passes revisit the modules whose facts changed. An indirect caller can depend on a change
   in a different module, so only a full pass with no changes can finish the analysis.
4. **The old verdict AND the new verdict.** The sweep includes a statement only when the existing
   side-effect flags say that it has effects and the analysis agrees. The existing flags carry
   decisions that the analysis must not override: `moduleSideEffects`, pure annotations,
   `manualPureFunctions`, `propertyReadSideEffects: false`, and on-demand side effects. The
   analysis never keeps a statement that the option-off build removes.
5. **Escape is the default.** A value that flows to a place that the analysis does not model gets
   the demand `whole`. Then every property of it stays, and every property value is unknown. A
   symbol that the engine includes for a reason other than a reference in a walked statement
   escapes: entry exports, an export of another module that a namespace object keeps, references
   from modules that the analysis does not cover, CommonJS interop. The modeled places are
   parameters and returns of known functions, elements of array literals, patterns, members of
   classes, and the keys of a namespace object. The analysis aims at the common shapes
   (configuration objects, flags, small helpers, unused arguments) and gives up early on the rest.
6. **Value and effect are separate questions.** What `o.b` holds and whether a read of `o.b` runs
   code have different answers. A read of a key with a getter is the call of the getter. A read
   of a different key of the same object is not (E2, and the dilemma of the RFC). So "give up on
   every object with a getter" is not used, and `propertyReadSideEffects: false` is not needed.
7. **A removed write still changes facts.** The effect check of a write applies the deopt of the
   write before it decides whether the write has an effect. So the analysis never folds a
   property that a removed write would change. A write has no effect only when nothing can read
   what it writes: the binding or the object is not included, and no setter runs (E4, W1). A
   write below a value that a getter or a call returns changes the objects that it can return.
8. **Initialization order is a part of the value.** A value is known only at a read that cannot
   see the binding uninitialized. Import cycles and hoisted functions make many reads in function
   bodies unsafe. The rules are syntactic and conservative, and they also decide TDZ effects. A
   `const` or a `let` in a function has the value of its initializer only at a read that runs
   after the initialization in the same run of its scope: a read later in the source with no
   function between, or a read in a function that code creates after the initialization. A
   function declaration is hoisted, so a read in it counts only when each reference to the
   declaration from outside it counts. A declaration in a `case` clause, and a read through a
   `with` scope, never count, because a jump or an object can skip the initialization.
   A function that a binding _holds_ gets the same rule as a function declaration. The binding is
   a `const`, a `let`, or a class, and its declaration creates the function but runs no code: an
   arrow or a function expression, an object literal of such values, literals, and bindings, or a
   class without a decorator, a static block, or a static field that runs code. Only a reference
   to the binding can then run the function. A `var` with one declaration, directly in a function
   body, gets its value one time in each run of the function, so it has the rule of a `let`. A
   class declaration in a function has its class at a read after the declaration. At the top
   level, a statement that only creates functions reaches nothing by itself. The first statement
   that refers to one of its bindings decides, as for a hoisted function.
   In an import cycle, the order of two modules is not known. But a module outside the cycle
   that imports it runs after the whole cycle, so a hoisted or held function of a cycle module
   runs before the cycle finished only through a top-level statement of the cycle that refers to
   it. The reference can go through the functions of other modules of the cycle, or through a
   namespace object, which reaches each export. A read in such a function is safe when each such
   statement runs after the initialization: a statement of the owner after the declaration, or a
   statement of a module that runs after the owner, when the owner is outside the cycle. A
   function that a statement creates exists only after the statement ran, so a read in it is
   safe when the owner is outside the cycle and runs first. A cycle with a module that the
   analysis does not cover, or with a direct `eval`, has no such reads: other code can call a
   function of the cycle.
9. **Widening.** The RFC leaves the widening policy to rolldown. The current settings: a path
   deeper than 8 keys becomes `whole`. A stored demand keeps at most 4096 nodes on each level
   below its top level: the keys of a node share the budget of the node, and a key with more keys
   below it than its share becomes `whole`. The top level has no limit, so an object with many
   read keys keeps its unread keys removable. Only a demand with more than one key on a level,
   such as a copy of the demand of a parameter, gets the width cap. A single path gets only the
   depth cap. An evaluation deeper than 64 levels is unknown. A deopt chain deeper than 64 recursive
   calls makes every object literal unknown. Consecutive members form one path, so each additional
   key costs no recursion. A write deopt that comes back to a binding, a parameter
   position, or the returns of a function with a longer path `K + P`, where `P` is the path in
   progress there, follows a cycle, for example a recursive call with `node.left`. It widens to
   `K + [None]`: the objects at `K` escape, and the walker gives `whole` to each value below an
   escaped object, so the escape covers each longer path. A deopt in progress with the same path
   and the same kind, or with `E + [None]` where the new path starts with `E`, covers a new deopt.
   Without the cycle rule and the width budget, a recursive visitor with `k` such calls can give
   its parameter up to about `k^32` deopt paths and `k^8` demand paths, and the build of Dash did
   not end (2026-10-26). A summary of a function (its return value or its effects) that an
   evaluation reaches 48 levels deep or more waits: the evaluation gives the pessimistic result
   and does not cache it, the analysis computes the summary from depth 0, and then it evaluates
   again. One evaluation does at most 64 such steps: each summary that it computes from depth 0,
   and each new try, is one step. A chain of 800 calls needs about 35 steps, so it still folds,
   and a much deeper chain gives the pessimistic result. Rollup widens a path to top on the first
   unknown write, and below a parameter it keeps only the first key of a path. This analysis
   widens one key of one object literal, or one whole object literal for a write with an unknown
   key, and it keeps the whole path below a parameter until the path comes back in a cycle.
10. **Edits by node id.** The link stage reads the AST but does not change it. The analysis
    records the node ids of the parts to remove or fold, and the module finalizer applies the
    edits before it visits the children of a node. So the finalizer never renames or rewrites
    code that the output does not contain.
11. **Builtins, like rollup.** The analysis knows the builtin methods of primitives, arrays, regular
    expression literals, `Object.prototype`, `Symbol`, `Symbol.for`, `Object.freeze`,
    `Object.defineProperty`, `Object.defineProperties`, `Object.values`, `Object.entries`, `Set`,
    `ArrayBuffer`, and the typed array constructors, and it assumes that no code replaces them. So a
    binding of a method of `Object`, like `const define = Object.defineProperty` or
    `const { defineProperty } = Object`, holds the same method. Rollup makes the same assumption.
    Like in rollup, a read of a property of the global object, or of a builtin constructor or
    namespace of ES2015, runs no code. The object can be a global reference, a property of the
    global object (`globalThis.Array`), or a binding of one of these. A read of the global object
    can have any key, also a key that the global object does not have. Only the builtins of ES2015
    are such objects, because a later builtin can be missing in an engine, and then
    `globalThis.X.key` throws. `window` and `self` name the global object only as global
    references, because the global object of Node.js has no property `window`.
    Rollup does not assume that the builtin prototypes have no other keys: a missing key of an
    object is unknown, apart from an integer key. The analysis uses the same rule, because a missing
    key that folds to `undefined` would remove a branch that a polyfill or a test helper enables.
    There are three exceptions. The checks of the conversions, the spreads, and `concat` assume that
    `Object.prototype` has no `Symbol.iterator`, `Symbol.toPrimitive`, `Symbol.isConcatSpreadable`,
    or `Symbol.toStringTag`. The check of the `Intl` options of `localeCompare` reads a missing
    option name as `undefined`. The check of a property descriptor assumes that `Object.prototype`
    has no `enumerable`, `configurable`, `value`, `writable`, `get`, or `set`. A program that adds
    these keys to `Object.prototype` breaks the builtins of most code, so the analysis does not
    support it. The checks follow the specifications: `ToIntegerOrInfinity`, `ToIndex`, `ToLength`,
    and `StringToNumber` for the numeric arguments, `OrdinaryToPrimitive` for an object that a
    method converts, the regular expression grammar for a pattern string, and ECMA-402 for a
    language tag, a locale list, and the `Intl.Collator` options.
12. **Parameters need every call.** A parameter has a value only when the analysis sees every
    call of its function: the function does not escape, does not read `arguments`, and has no
    call that the analysis cannot follow (`call`, `apply`, `bind`, a callback of unknown code).
    Each call that included code or an effect check reaches goes into the facts. Facts only grow,
    so a call that appears later can weaken the parameter value. Two different objects have no
    shared identity, but both are truthy. A later call can omit the argument, so the join must
    still check that call before folding a guard on the parameter.
13. **`try` blocks, like rollup.** oxc treats some code that can throw as pure, for example
    `new WeakSet([1])` and `new ArrayBuffer(-1)`. A _catching `try` block_ is the block of a
    `try` statement that can discard a throw of the block: the statement has a `catch` clause, or
    its `finally` block has a `return`, a `break`, or a `continue`. The code that runs after such
    a block sees whether the block threw. So such a block with code in it has an effect, and in
    that block the analysis removes only code that never runs: a dead branch, or a statement
    after a jump. A folded `if` keeps its test there. A function can also run in such a block.
    When the block reads a parameter, or the `arguments` object, each argument at that position
    keeps the code that runs, and so does the body of a function that the argument gives. Rollup
    does the same by default (`treeshake.tryCatchDeoptimization`), but for each `try` statement,
    and for a parameter only when the block calls it directly. Outside such code, the analysis
    assumes, like rollup, that code that oxc treats as pure does not throw. `new` of a typed
    array is an exception: the analysis checks its arguments itself, because the check is simple.
    With `treeshake.tryCatchDeoptimization: false`, a catching `try` block is like other code,
    and its arguments are too, like in rollup. Only the analysis reads the option: without it, a
    `try` statement gets no special treatment.

## Analyzed modules

The analysis covers a module only when all of these conditions are true. A module that it does
not cover uses the existing behavior, and the values that it exports are unknown.

| Condition                                                         | Why                                                                                             |
| ----------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| not the runtime module                                            | Its helpers belong to the generate stage.                                                       |
| ES module or no exports, with `WrapKind::None` or `WrapKind::Esm` | CommonJS exports are properties of `module.exports`, and a caller can observe the whole object. |
| outside an `import defer` wrapper                                 | The first namespace access can itself trigger evaluation.                                       |
| module type JS, JSX, TS, or TSX                                   | Other types (JSON, CSS, assets) have generated or no ASTs.                                      |
| no lazy export                                                    | The AST is generated later.                                                                     |
| side effects are not `NoTreeshake`                                | The user asked to keep the module as it is.                                                     |

Property demand and initialization order are separate. In a lazy ESM initializer,
`names.first` demands the `first` property even when the linker cannot prove that the
binding has initialized. Folding that read to a value would also remove a possible early
read in a cycle. The analysis keeps the read in place. For `messages.hello()` it can keep
just `hello` if the method ignores `this` and the receiver and method are stable. Otherwise
the call can observe any property of the receiver. See [implementation.md](./implementation.md).

The first version also excluded modules with a direct `eval`, modules affected by top-level
await, and every module of a build with `treeshake.propertyWriteSideEffects: false`. Those gates
are gone (G15, O1):

- **Direct `eval`.** An `eval` in code that the output does not include never runs, so it changes
  no fact. When the walker reaches a direct `eval` in included code, every binding of the module
  escapes and becomes unknown (an import only escapes, because `eval` cannot write it). The sweep
  then keeps the module's declarations and imports. Waiting for a live call matters because an
  import kept too early can pull in another module with a dead `eval`. An
  indirect `eval` runs in the global scope and cannot see a module binding.
- **Top-level await.** The output keeps the statement order of each module, and an importer runs
  only after the module with the `await` finishes. An `await` pauses the evaluation but does not
  change that order, so the init-safety rules still hold. Code that runs during the pause, for
  example a promise callback, reaches the bindings of the module only through a function or an
  object that an earlier statement gave out. That statement comes before each declaration after
  the `await`, so a read in that function is not init safe. The other facts do not depend on the
  order: a write anywhere makes the value unknown everywhere.
- **`propertyWriteSideEffects: false`.** With this option, the existing flags call each property
  write free of effects. The engine includes a statement that writes a property of a binding only
  when it includes the binding, and the sweep never asks the analysis about it. So each pass
  first applies the write deopts of such statements that the engine did not include yet. A fold
  never depends on a value that such a write can change.

## How each gap closes

| Gap    | Mechanism                                                                                                                                          |
| ------ | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| H1, H2 | Each binding has a demand: a tree of the property paths that included code reads. An object literal keeps the properties on a demanded path.       |
| H3     | `'k' in ns` folds to a boolean from the resolved exports, so the statement no longer references `ns`. `ns.a` still resolves to the export.         |
| E1     | A read of a key of a known object literal with no getter at that key has no effect, so the sweep does not include `API.USERS;`.                    |
| E2     | The getter check looks at the read key only.                                                                                                       |
| E3     | A spread of a known object literal with no getters has no effect.                                                                                  |
| E4     | A write to a property of an object or a function that is not included has no effect.                                                               |
| T1, T2 | A call of a known function has the value that every `return` of the function gives. The value can come from a property path.                       |
| T3     | An argument goes when the known callee never reads the parameter and the argument has no effect.                                                   |
| W1     | A write to a `var`, or to an initialized `let`, that is not included has no effect. So a call of a function that only writes such a flag has none. |
| W2     | The fixpoint is optimistic: a write in a dead branch never runs, so the binding is never reassigned, and the next `if` folds too.                  |
| W3     | The analysis runs on the whole module graph before chunking.                                                                                       |

The groups of the supplement:

| Group | Mechanism                                                                                                                                                                                                                                                                                    |
| ----- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| G1    | A parameter has the join of the arguments of every recorded call (principle 12). A destructured parameter follows its pattern.                                                                                                                                                               |
| G2    | The demand on a parameter goes to the arguments of the recorded calls. A write through a parameter deopts the argument of each recorded call, also of a call that comes later.                                                                                                               |
| G3    | A function declaration in a function has a value. An object literal in a function keeps only the paths that its reads demand.                                                                                                                                                                |
| G4    | A pattern demands only its keys. A rest element that no code reads reads each key, which runs the getters, but uses no value.                                                                                                                                                                |
| G5    | A getter that does not read `this` has the value that its returns give. A read of it has the effects of a call of it.                                                                                                                                                                        |
| G6    | A write that runs a setter has the effects of a call of the setter.                                                                                                                                                                                                                          |
| G7    | `__proto__: value` with an object literal or `null` gives a known prototype. A read or a write of a key that the literal does not define goes to the prototype.                                                                                                                              |
| G8    | An array literal is an entity like an object literal, with indexes, holes, and `length`.                                                                                                                                                                                                     |
| G9    | A call of a known array method has the effects of its callback and of the conversions of its arguments. `push`, `pop`, `shift`, and `unshift` change the array.                                                                                                                              |
| G10   | A known method of a string, a number, a boolean, a regular expression literal, or `Object.prototype` has no effect when no argument conversion runs code and no `RangeError` can occur. So do `Symbol()` with a primitive description and `Object.freeze` of an object that is not included. |
| G11   | A function object that did not escape has data properties only. `X.prototype.k` goes to the prototype of a known constructor.                                                                                                                                                                |
| G12   | An optional read or call of a known value that is not nullish is the plain read or call. On a nullish value, it reads and calls nothing.                                                                                                                                                     |
| G13   | The statements after a jump that always runs never run. A `for...in` loop over a known object enumerates its keys without user code, so only the body decides.                                                                                                                               |
| G14   | A class is an entity with static members, a prototype, and a constructor. `new` of a known class or ES5 constructor checks the constructor with `this` as the new object.                                                                                                                    |
| G15   | The `eval`, top-level await, and write gates are gone (see "Analyzed modules").                                                                                                                                                                                                              |
| G16   | A symbol from `Symbol()` is a primitive key, so its conversion runs no code. A read of an unknown primitive key of a known object with no getter and no `__proto__` key has no effect.                                                                                                       |
| G17   | A `delete` of a key of an object that is not included, not frozen, and not escaped has no effect. A later read of the key can reach the prototype.                                                                                                                                           |
| G18   | A property that a later definition of the same key replaces goes, unless unknown code can list the keys.                                                                                                                                                                                     |
| O1    | `propertyWriteSideEffects: false` no longer turns the analysis off (see "Analyzed modules").                                                                                                                                                                                                 |

The groups of the further comparison (2026-10-23):

| Group | Mechanism                                                                                                                                                                                                                                                                                                                                                                               |
| ----- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| N1    | `Value::Prim` is a primitive with an unknown value. It is never a symbol or a BigInt, so its conversion runs no code. Arithmetic, bitwise, and comparison operators on literals fold with the rules of JavaScript: `ToInt32`, shift counts modulo 32, UTF-16 order for strings, and only exact powers. An unknown condition with equal alternatives gives the join of the alternatives. |
| N2    | A local `const` or `let` has the value of its initializer at a read that cannot see it uninitialized (principle 8).                                                                                                                                                                                                                                                                     |
| N3    | A write of an array index changes only that index, and `length` when the index is past the end. A write of `length` changes each index. A write of another key changes only the key.                                                                                                                                                                                                    |
| N4    | `new` of a function expression that is not a method checks its body. The default constructor of a derived class runs the parent constructor with the new object, then the fields. `extends null` throws. When a parent constructor can return a value, a derived class with fields is unknown, because the returned object gets the fields (R14 refines this).                          |
| N5    | `concat`, `flat` (to a depth of 1, R4 removes the limit), `flatMap`, `reduce`, `reduceRight`, `reverse`, `sort`, `splice`, `copyWithin`, and `fill` of a known array. A method that only moves or removes elements keeps the element values known.                                                                                                                                      |
| N6    | The call record of a builtin gives the parameters of the callback values: the join of the elements, a number for the index, the array, and the accumulator of a reducer.                                                                                                                                                                                                                |
| N7    | `repeat`, `padStart`, `padEnd`, `normalize`, `match`, `matchAll`, `search`, `localeCompare`, `toLocaleLowerCase`, and `toLocaleUpperCase` with arguments that cannot throw: a length below the smallest engine limit, a known normalization form, a plain pattern, the `g` flag for `matchAll`, and a simple language tag (R8 and R9 widen the last two).                               |
| N8    | A number method ignores the arguments after the first.                                                                                                                                                                                                                                                                                                                                  |
| N9    | `Object.freeze` of a new array, function, or regular expression literal has no effect. `Object.values` and `Object.entries` of an object literal with no getters, of an array literal, or of a primitive that is not `null` or `undefined` have no effect.                                                                                                                              |
| N10   | `Value::RegExp` is a regular expression literal with entity facts, so an alias of it is known. `exec` and `test` change `lastIndex` only with the `g` or `y` flag, and the change is an effect only when included code can read the object.                                                                                                                                             |
| N11   | `new` of a typed array with no argument, a length from 0 to 65536, or an array literal of primitive values has no effect (R13 widens this).                                                                                                                                                                                                                                             |
| N12   | A summary that an evaluation reaches 48 levels deep waits, and the analysis evaluates again (principle 9).                                                                                                                                                                                                                                                                              |

The groups of the third comparison (2026-10-23):

| Group | Mechanism                                                                                                                                                                                                                                                                                                           |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| R1    | A function that a `const`, a `let`, or a class holds, a `var` directly in a function body, a class declaration in a function, and a top-level statement that only creates functions (principle 8).                                                                                                                  |
| R2    | `export default <binding>` reuses the symbol of the binding. The declaration of the default export is the declaration of the binding, so the binding stays unique.                                                                                                                                                  |
| R3    | `Value::Unknown` and `Value::Prim` keep a truth value: always truthy, always falsy, or either. A join keeps a truth value that all its values share, so `x && false` is falsy.                                                                                                                                      |
| R4    | `flat` to any depth, with the depth from `ToIntegerOrInfinity`. `concat` of an object literal that did not escape, with no unknown keys and an ordinary or `null` prototype, adds it as one element.                                                                                                                |
| R5    | A write of a known value to an array index, `push`, `unshift`, `splice`, and `fill` record the values that they store. The element join reads the literal, the spreads of known arrays and strings, and the recorded values.                                                                                        |
| R6    | The accumulator of a reducer has a value when each call record passes a primitive, also with more than one record. A default on the accumulator is allowed.                                                                                                                                                         |
| R7    | `OrdinaryToPrimitive` of an object literal that did not escape: the analysis calls its `valueOf` and `toString` in the order of the hint, and the conversion is pure when the first method that gives a primitive is pure.                                                                                          |
| R8    | ECMA-402 checks: a language tag of UTS 35 (a subset, no `t` extension), a locale list of such tags, and the `Intl.Collator` options of `localeCompare`.                                                                                                                                                             |
| R9    | A pattern string of `match`, `matchAll`, or `search` is pure when it compiles with the regular expression parser of oxc.                                                                                                                                                                                            |
| R10   | Each known method has an arity. The arguments after the arity are not converted, so only their own effects count.                                                                                                                                                                                                   |
| R11   | Number and string methods convert their arguments with `ToIntegerOrInfinity`, also a string, `null`, or a boolean.                                                                                                                                                                                                  |
| R12   | `Object.freeze` ignores its other arguments. Of a function that did not escape, it is pure when no included code reads the function. It marks the function as frozen, so that a write to it has an effect. `Object.values` and `Object.entries` of a function or a regular expression that did not escape are pure. |
| R13   | The typed array constructors follow the specification: a length from `ToIndex` up to 1 MiB, a buffer with an offset and a length that fit, a typed array with the same content type, and an array-like object or array of primitives.                                                                               |
| R14   | When each `return` of a parent constructor gives an object literal, the fields of a derived class define new properties on a new object, so they have only the effects of their initializers.                                                                                                                       |
| R15   | With the option on, each dynamic entry of a cycle of dynamic imports gets the check whether it is still needed. When the inclusion ends, the import records of each dead entry become unused.                                                                                                                       |
| R16   | The depth retry has 64 steps (principle 9).                                                                                                                                                                                                                                                                         |
| O2    | `treeshake.tryCatchDeoptimization` (default `true`) turns principle 13 off when it is `false`.                                                                                                                                                                                                                      |

The cases of the treeshake-test repository (2026-10-23):

| Case                                | Mechanism                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `11221-no-side-effects-export-list` | With `treeshake.annotations` on, a call of a function with a `/*#__NO_SIDE_EFFECTS__*/` comment has no effects, like in rollup, also when an export list exports the function. So does `new` of such an ES5 constructor. `new` of an arrow function or a method throws, so it keeps its effect. An array pattern of a string or of an array literal that did not escape runs the builtin iterator, which runs no user code. Such a pattern demands only `length` and its indexes. |
| `3755-constant-return`              | A nested `let` or `const` declaration goes when included code never reads or writes its bindings and the declaration has no effect, like rollup removes a declarator whose variable it does not include. A `var` stays (see "Known limitations").                                                                                                                                                                                                                                 |
| `3755-fn-property-assign`           | A `for...of` loop with a fresh `let` or `const` binding, over a string or an array literal that did not escape, runs no user code, so only the body decides. The loop variable takes each element: a write with it as a computed key writes each element key, and a write through it writes an element at an unknown index. A loop whose body changes the array stays, because it can run forever. Rollup keeps each `for...of` loop.                                             |
| `8582-effect-proto-spread`          | A spread of an object literal has an effect only when unknown code can reach the object or the literal has a getter. A method that reads `this` does not count, like in rollup. `Symbol.for` with a primitive key gives a symbol, like `Symbol()`. A comparison or a `!` with a known boolean value and no effects folds to `true` or `false` also in a value position. Then the statement no longer reads the operands, so an argument that only the comparison reads goes.      |

The gaps of the svelte output-size check (sveltejs/vite-plugin-svelte#1143, 2026-11-02):

| Gap | Mechanism                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| S1  | A dead branch of a folded `if` statement, and a statement after a jump that always runs, go also when they declare a `var`. The walker does not walk them, so a write in them does not make a binding unknown (W2). A `var` binding that they declare stays as `var a, b;` without initializers when included code reads or writes it, when it is in the module scope, or when it has another declaration.                                 |
| S2  | A read in a function of a module in an import cycle has a value when no top-level statement of the cycle can call the function before the initialization (principle 8). So svelte's `hydrating` and mode flags fold in the modules that are in a cycle with their owner or that are in a cycle themselves.                                                                                                                                 |
| S3  | The walker walks the body of each method, getter, setter, and constructor of a class like the body of a function that unknown code calls. So a dead branch in a method goes, a write in that branch does not make a binding unknown (W2), and an object that only a method reads keeps only the properties that it reads. The other parts of a class still escape. With S2, the methods of svelte's `BranchManager` lose `if (hydrating)`. |
| S4  | A nested function declaration goes when included code never reads or writes its binding, the binding has no other declaration, and the code is strict. The walker does not walk the body of such a function, so the references in it do not include their bindings. So in the codemirror case of rolldown#8195, the function that creates the editor goes, and the `@codemirror` modules that only it refers to go too.                    |

The gaps of the rollup gap list (2026-11-04):

| Gap    | Mechanism                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #11465 | The namespace statement is a walked statement. It keeps only the exports at the keys that the demand on the namespace object names, so a read through an alias (`const alias = ns`) keeps only the exports that it reads, like in rollup. A namespace object that escapes, or that a rest element reads, keeps every export.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| #11411 | `Object.defineProperty` and `Object.defineProperties` of a new object literal, array literal, function, or class have no effect when each key converts without user code, no key is `length` of the array or `prototype`, `arguments`, or `caller` of the function or class, no code of the class can reach the class, and each descriptor passes the check: an object literal with no spread, no getter or setter at a field, and an ordinary or `null` prototype, where `get` and `set` are callable or `undefined`, and a descriptor with `get` or `set` has no `value` or `writable`. The descriptor can come from a binding, a call, or a parameter, when no visited write changed a field and no unknown code can reach it. A new object has no other reference and is extensible, so the definition cannot throw. The same calls on a held object or array literal have no effect when no other code can see it: each other reference to the `let` or `const` binding is such a call or a later `Object.freeze`, each call is a statement after the declaration in the same list, and the keys are literals. A later definition of a key is valid when the property is configurable, or when each field of the descriptor has the same primitive literal value in the last definition of the key. An alias of a method of `Object` is the method. `Object.freeze` of a held array or class has the rule of a held object, and a write to a frozen array or class has an effect. |
| #8582  | With `treeshake.annotations` on, a `/*#__PURE__*/` call or `new` has only the effects of its arguments, like in rollup and oxc. So does a call or `new` that matches `manualPureFunctions`. The callee does not count, also when it reads a property of an unknown value. Like in rollup, a read of a property of the global object or of a builtin constructor or namespace of ES2015 runs no code, also through a binding like `const Array = globalThis.Array` (principle 11). A write to the `prototype` of a function that `new` can call has no effect when no included code uses the function, because the function has its own writable `prototype`. Other functions keep the effect, because the write can reach a property that code added to `Function.prototype`. A computed key that reads a `const` of an earlier statement with a primitive literal value converts with no code, so the class holds its methods. Before, such calls, reads, and writes kept statements in `Schema.js`, `Array.js`, and `internal/effect.js` of effect, and the statements included other modules. The output DCE then removed the statements, but not the declarations that they included, which read each other. Now the output has no top-level entry that rollup does not have, and it has 106,586 bytes without whitespace (rollup: 107,563).                                                                                                                                       |

## `treeshake.propertyReadSideEffects`

The option has three values. The default is `true`.

| Value      | Option off                         | Option on                                                                                 |
| ---------- | ---------------------------------- | ----------------------------------------------------------------------------------------- |
| `true`     | Every property read has an effect. | The analysis asks the object, like rollup's `true`.                                       |
| `'always'` | Every property read has an effect. | Every property read has an effect, like rollup's `'always'`. Namespace reads are exports. |
| `false`    | No property read has an effect.    | No property read has an effect.                                                           |

Before the supplement, the default was `'always'`, and the analysis could not tell an explicit
`'always'` from the default. The RFC proposed a separate `true` value, and the option has it now.
With the option off, `true` and `'always'` give the same flags, so a build without
`experimental.advancedTreeshaking` does not change.

## Known limitations

- A class whose value is used keeps every member. An unused anonymous class can keep just
  its `extends` clause when evaluating the body has no effects. For a named class, a closure
  created in the `extends` clause can capture its name, so the body stays.
  The walker walks the body of each retained method, getter, setter, and
  constructor like the body of a function that unknown code calls (S3). So the parameters of a
  method are unknown, and each value that a method returns escapes. Each value in the other parts
  of a class escapes: decorators, computed keys, `extends`, fields, static blocks, and `accessor`
  properties.
- `new` of a derived class with an explicit constructor (which calls `super()`), of a class with
  a decorator or an `accessor` property, or of a derived class with fields whose parent
  constructor can return a value that is not an object literal, goes to oxc's check.
- The analysis does not track instances. The value of a property of `new X()` is unknown, also
  for a method of the prototype.
- A `const` or a `let` in a function has a value only at a read that principle 8 accepts. A read
  in a function that code creates before the initialization is unknown, also when the function
  runs after it, unless a binding holds the function. A `var` in a block or a loop, or with more
  than one declaration, is unknown.
- The accumulator of a reducer has a value only when each call record gives a primitive and the
  first parameter is a plain binding.
- One evaluation does at most 64 steps of the depth retry (principle 9).
- A write through a parameter of a recursive function makes the objects below the member that the
  recursive call passes escape (principle 9). So such a tree keeps every property below its top
  object. A chain of calls without a cycle, where each function passes members of its parameter to
  more than one call, still gives one deopt path for each chain. Only the depth limit of 64 bounds
  such chains.
- For both option values, other passes remove some code that throws, and the analysis cannot
  keep it. A read, in another `case` clause, of a `const` with a constant initializer goes. The
  DCE of the scan stage removes `new ArrayBuffer(-1)` and `decodeURIComponent('%')`, also from a
  catching `try` block, before the analysis runs.
- Principle 13 follows only the parameters of a known callee. Code that a catching `try` block
  reaches in another way loses the code that oxc treats as pure, like in rollup: a local function
  that the block calls, a getter, a method of a class, a value that an alias of the parameter
  holds, or a callback that unknown code calls.
- Only `if`, `?:`, `&&`, `||`, `??`, `'k' in ns`, and a comparison or a `!` with a known boolean
  value fold. Rollup also folds a unary expression whose value is not a boolean, for example
  `typeof x` to `"number"`.
- A nested `var` declaration in code that runs stays, also when no included code reads its
  bindings. In sloppy mode, a `var` that redeclares a parameter writes the parameter, and the
  `arguments` object can read it. A `var` declaration in code that never runs goes (S1).
- A nested function declaration stays in sloppy code, and when its binding has another
  declaration (S4). In sloppy code, a function declaration in a block also writes a `var` binding
  of the enclosing function (Annex B), and the scopes do not show that binding. The analysis
  walks sloppy code only in a `.cjs` or `.cts` module with no exports that
  `experimental.onDemandWrapping.commonjs` does not wrap. There, the walker still removes a block
  with such a declaration as a statement with no effect, so a read of the binding after the block
  throws. This is a bug. An ESM output breaks such a read also with the option off, because the
  output is strict code.
- An object literal that the walker visits escapes when one of its methods reads `this`. So a
  spread of an included object with such a method stays.
- `Object.defineProperty` and `Object.defineProperties` of a held object stay when other code also
  refers to the binding, also code that does not run, when a call is not a statement in the list of
  the declaration (for example in a loop), or when a key is not a string or number literal. A later
  definition of a key also stays when the rule cannot show that it is valid, for example
  `writable: false` after a definition that kept `writable: true`, or a descriptor in a binding.
  Rollup removes such a call when no included code uses the object, also when the call throws. A
  definition throws on a frozen object and on a key that an earlier definition made not
  configurable, so the rule must see each use of the object. A binding with one use goes before the
  analysis runs: the DCE of `pre_process_ecma_ast` puts the literal into the call. A held function
  or class stays. `Object.freeze` of an object literal, an array literal, or a class in a function
  stays, because it has no top-level holder, also after the definitions on it go.
  `Object.freeze(class {})` stays for the same reason: `freeze_effects` handles a class only through
  a top-level binding.
- A BigInt key in a binding stays, for example `const key = 1n` as the key of
  `Object.defineProperty({}, key, descriptor)`, because the value facts have no BigInt value. A
  BigInt literal in the call goes.
- A namespace object keeps the getter of each inlinable constant export and of each export that
  other code includes, also when no code reads its key through the namespace object. The
  finalizer emits these getters also when the namespace statement does not keep their exports, so
  the chunk of the namespace object still imports such an export. A kept export of another module
  (a re-export) escapes, so the paths below it stay. The namespace statement also keeps its entry
  for each namespace object that the module re-exports (`export * as sub`), because the generate
  stage decides if that object stays. So the module of that object can stay a dependency of the
  chunk of the namespace object.
- For both option values, two oxc passes assume that no read runs in the temporal dead zone: the
  DCE of the scan stage (`keep_track_of_pure_functions`) and the DCE of the output
  (`output.minify`, `'dce-only'` by default in the JS API). Rolldown documents that it does not
  keep TDZ semantics (`docs/guide/troubleshooting.md`). So a call that throws a TDZ error in the
  source can go, for example `get()` in
  `const get = () => flag; try { get() } catch {} const flag = false`. Each pass alone removes the
  call. The analysis does not cause this and does not fix it.

## Rejected alternatives

- **The minifier:** see principle 2.
- **A separate pass after the inclusion:** the analysis must feed the inclusion. A statement in
  W2 becomes dead only after another fact, and a statement that becomes alive needs the engine to
  include its references.
- **One option per dimension:** the chain of the RFC gets almost nothing from a subset of the
  dimensions.
- **A pessimistic analysis:** it cannot close W2.
- **AST edits in the link stage:** the link stage shares the AST as read-only data. The finalizer
  is where rolldown changes code.
- **A missing key folds to `undefined`:** the first version did this. It is not sound when code
  adds a key to `Object.prototype`, and rollup does not do it (principle 11).
- **A write of a key that the value does not own keeps its effect:** a setter or a read-only
  property that code adds to a builtin prototype can catch such a write. Rollup removes these
  writes, and the E4 baseline needs the removal: `txt.impl = _txt` writes a key that the arrow
  function does not own. So the contract excludes these properties instead. The analysis still
  keeps a write to `prototype` of a function with no own `prototype` (an arrow function, an async
  function, or a method), which is more than the contract needs.
- **A `try` block like other code:** the earlier versions did this. oxc treats some throws as
  pure, so the analysis removed a `try` statement whose `catch` clause runs, for example around
  `new WeakSet([1])` (principle 13).
- **Only the `try` block itself:** the first version of principle 13 did this. A callback that the
  block calls through a parameter lost its throw, for example in
  `attempt(() => new WeakSet([1]))`, and the option-off build keeps that throw.
- **Each function that a catching `try` block reads:** such a function would keep all of its code
  that runs, and so would each function that it reads. Many programs call their main code from a
  `try` block, so the analysis would remove almost nothing. Rollup also follows only parameters.
- **A cap on the length of a deopt path:** a first local patch for Dash made every object literal
  unknown when a path got longer than 16 keys. It fired after about 300 deopts, so most removal
  stopped, and the paths below the cap still grow exponentially with the number of recursive
  calls. The cycle rule of principle 9 stops at the first repeat instead.
- **Only the first key below a parameter, like rollup:** this bounds the deopts, but it gives up
  below the first key also for code without recursion, for example `opts.debug.level`.
- **A `var` that holds a function:** a `var` keeps its value from one run of a loop body to the
  next. A closure from an earlier run can then run before the declaration in a later run, and it
  reads the bindings of the earlier run, which a `continue` can leave uninitialized. So only a
  `let`, a `const`, or a class holds a function (principle 8).
- **A method that reads `this` makes a spread an effect:** the earlier rule. A spread copies own
  properties only, and only unknown code can add a getter to an object literal. A call that can
  give `this` to unknown code makes the object escape, so the rule only kept spreads that rollup
  removes (case `8582-effect-proto-spread`).
- **A site that names its function:** the top-level rule of principle 8 works per statement,
  because a site knows only its statement. A site with the function would accept a statement that
  also runs code, but every value and cache key would grow.
- **A value rule for a held definition target, like the freeze rule:** `Object.freeze` of a held
  object has an effect only when included code reads the binding, and the frozen fact makes each
  later write an effect. A definition can add a getter, a setter, a property that is not writable,
  or a `toString` method. So each read, write, spread, `Object.values` call, and conversion of the
  object would need a new fact, and a path that misses the fact is a soundness bug. The rule for a
  held target (#11411) is syntactic instead: it accepts only an object that no code apart from the
  definitions and a later freeze can reach. A descriptor uses the value facts, because the
  definition only reads it: the check needs only that no write changed a field and that no unknown
  code can reach the object.

## Unresolved questions

- The build-time budget. A large module can still require many walks when only one statement
  changes. Tracking dependencies between statements would need to cover indirect calls, writes
  through parameters and cached summaries. Before limiting intermediate walks to changed
  modules, an optimized build with every export kept took 18 ms for acorn (8 ms off), 93 ms
  for terser (13 ms off), 97 ms for rollup (30 ms off), and 368 ms for vite (58 ms off)
  (median of 3 or more runs, 2026-10-26). Dash needs a new measurement after the widening of
  principle 9.
- When the default flips, and whether the option stays as a way to bisect.
- Whether the analysis should feed oxc or replace a part of its folding, so that two passes do
  not prove the same fact.
- Which plugins expect that a write to an object that nothing reads stays (E4).

## Related

- [implementation.md](./implementation.md) — the machinery that realizes this
- `../linking/module-execution-order/implementation.md` — the execution order that the init-safety
  rules use
- `../linking/reference-needed-symbols/implementation.md` — the references that the link stage
  adds to statements, which the reference filter keeps
