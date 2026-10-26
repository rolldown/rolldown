# CommonJS require tracking — Design & Principles

## Summary

With `treeshake.commonjs: { requireUsage: true }`, rolldown names the exports that each `require()` result reads. A `require()`d module then keeps only those exports, as an `import`ed module does today. Without the option, a `require()` keeps every export of a CommonJS module and the whole namespace object of an ES module.

The option defaults to `false`. `commonjs: true` and `commonjs: false` keep their meaning, and `requireUsage` has no effect when CommonJS tree shaking or tree shaking is off.

The option keeps these properties:

- **Evaluation order.** The `require()` call stays in place, and the wrapper still runs the module body at the first call.
- **Exports object identity.** One module has one exports object.
- **Side effects.** A statement that does more than write an unread export stays.
- **Interop.** `__toESM`, `__toCommonJS` and the `__esModule` flag do not change.

The option changes one property: **the key set of the exports object**, and of the object that `__toCommonJS` returns for an ES module. An unread export is not an own property any more. Code in the bundle cannot see this, because a read of the whole value keeps every export. Code that a `banner`, a `footer` or a `renderChunk` hook adds is out of scope.

This change also adds the `require()` rule, which needs no new option. A statement whose only side effect is to run required modules goes away when no required module has side effects and no other code can run those modules. The rule runs when CommonJS tree shaking is on, which is the default, and `treeshake.commonjs: false` turns it off. See principle 8.

For the machinery, see [implementation.md](./implementation.md).

## Design principles

### 1. Reuse the inclusion engine

A named read includes the same symbol that an `import` of that name includes: the facade symbol of a CommonJS export, or the export symbol of an ES module. The chunking, rendering, interop and wrapper passes see the same shapes as before, with fewer statements inside the wrapper and fewer getters in the namespace object.

### 2. Complete by construction

A `require()` record is tracked only when every reference of its binding is a named read. The scanner counts the named reads and compares the count with the number of resolved references of the symbol. A difference makes the record untracked. Thus a form that the scanner does not know keeps every export, and a gap in the list of forms can cost size but not correctness.

A named read must give the exact key: `lib.foo`, `lib['foo']`, ``lib[`foo`]``, or an identifier, string or template key in a pattern. The scanner does not convert a number key or a regex key to a string, because oxc and JavaScript convert some of them differently. For example, oxc gives `'1000000000000000000000'` for the key `1e21`, and JavaScript gives `'1e+21'`. Such a key makes the record untracked, which costs size only.

### 3. The union is computed at inclusion time

The RFC asks where rolldown computes the union of the reads over all importers, and it proposes the link stage. This design pushes the reads when the inclusion pass includes the statement that holds the `require()` call:

- The inclusion pass is a monotone fixpoint. It never removes a pushed symbol, so the included exports are the union over the included importers.
- A late importer, for example a dynamic entry that the fixpoint finds, adds its reads when its statement joins. A link-stage union cannot see that importer. The `two_importers` and `esm_target` fixtures test this case.
- A `require()` in a statement that is not included adds no read.

### 4. A write or a `delete` through the binding makes the record untracked

The RFC leaves this question open. `lib.bar = 1` writes a property of the exports object, and the module's own write and the importer's write target one slot. This design makes the record untracked. The alternative is to join the `written_cjs_exports` list that the `import` path uses. That alternative can come later, because such writes are rare.

### 5. A called read narrows only when the function does not read `this`

`lib.foo()` passes the exports object as `this`, or for an ES module the object that `__toCommonJS` returns. `foo` can then read any export through `this`. A called name narrows only when its export has the `NeverReadsThis` flag. Otherwise the record keeps every export. The scanner sets the flag on a CommonJS facade only when the option is on, so the flags do not change the default output.

### 6. An ES module target narrows only when the namespace lists all its names

The namespace object of an ES module shrinks to the getters of the read exports. The design excludes a target when the object can have names that the module does not list, or when `require()` returns another value:

- a module that is not JS, JSX, TS or TSX, for example JSON, which has a synthesized namespace;
- a module with dynamic exports, for example `export * from './a.cjs'`;
- a module with `export * from` an external module;
- a module with a `module.exports` export, because `__toCommonJS` then returns that export.

### 7. Entries and `eval` stay untracked

An entry's exports are its public interface, so the existing entry rule keeps them. A direct `eval` can read any binding, so a module with `eval` tracks no record.

### 8. A `require()` call has the side effects of the required module

The scanner sees `require` as an unknown global, so a `require()` call is a side effect. But a call with an import record only runs the required module, and the link stage knows the side effects of that module. Thus rolldown removes a statement whose only side effect is to run required modules, when no required module has side effects and no other code can run them. The RFC section "Optimization: a resolved require call is not a side effect" proposes this rule.

The rule has four parts:

1. The scanner marks a statement when its only side effects come from `require()` calls with an import record.
2. The link stage removes the mark when other code can run a required module (see below).
3. The verdict of a module does not count a marked statement. `determine_side_effects` adds the side effects of each required module to the importer instead. Without this part, a chain of such statements keeps every module, because each importer counts its own `require()` call.
4. When no required module of a marked statement has side effects, the link stage removes the side effect of the statement.

A `require()` call has no side effects of its own only when the statement stores, discards or tests the result, or reads a property of it. Another use of the result can run code of the required module, also when that module has no side effects: a pattern iterates the result or reads its properties, and an operator or a call converts it with `valueOf` or `toString`. Oxc counts some of these uses of an unknown value as side-effect free, for example `String(x)` and `isNaN(x)`, and rolldown counts `const [a] = x` the same way. Thus the scanner checks the position of each call itself (see [implementation.md](./implementation.md#the-scanner-mark)). A property read follows `propertyReadSideEffects`, as for any other value.

The rule gives a `require()` call the verdict that a bare `import` of the same module already gets. That verdict comes from `sideEffects` in `package.json`, from `treeshake.moduleSideEffects`, and from the analysis.

A `require()` call also sets the time of the first run of the required module. An `import` is hoisted, and without `strictExecutionOrder` the module order puts the module at the place of its first `import`, also when a bare `import` of it goes away. A `require()` call stays where the source has it. When rolldown removes the call, the module runs at its next `require()` call, or not at all. A module with no side effects can still read a value that changes in between: `typeof window`, `Date.now()`, a live binding, or the partial exports of a module of a cycle. Thus the verdict is not enough, and the link stage keeps the mark of a statement only when no other code can run the required modules:

- the statement holds each import record of each required module, and
- each module that a required module reaches has exactly one importer module, and it is not an entry.

Then a removed statement runs none of these modules, so no code can see a different value. The check does not look at the code of a module. The scanner flag `ExecutionOrderSensitive` could show that a module reads no state that can change, but it is not complete without `strictExecutionOrder`. For example, it misses the global read in `exports.isBrowser = (() => typeof window !== 'undefined')()`. Thus a module that two importers share keeps the statement, also when the module reads no state. That is the cost of the check: a helper of two barrel leaves keeps the unused leaf.

The check also corrects the module verdict. The verdict does not count a marked statement, so without the check, a bare `import` of a module whose only statement requires a shared module went away, and the shared module ran later.

A `"sideEffects": false` package follows the same check. A `require()` of it goes away when no other code can run its modules, also when the package logs a message. esbuild keeps that call in its `package_json_side_effects_false_keep_bare_import_and_require_*` cases, and rolldown keeps it there too: in each case, a bare `import` of the package is a second importer.

The RFC calls the optimization separable, and it gives it no option. The rule needs no named reads, so it does not depend on `requireUsage`. It is part of CommonJS tree shaking, so `treeshake.commonjs: false` turns it off. Thus it changes the default output (see [Smaller default output](#smaller-default-output)).

The rule also needs `module.exports = …` to have no side effects. Before, the scanner counted that write as an unknown side effect, so the rule could not remove a `require()` of the common shape `module.exports = value`. Now `module.exports = …` counts as a CommonJS export write, as `exports.foo = …` does. The write sets only the `exports` property of the module object. When another module requires the module, that object is a parameter of the `__commonJSMin` wrapper, so only a `require()` result shows the write. `module.exports.foo = …` does not count: `module.exports` can hold any value at that time, and a setter of that value can run code. Only `=` and the logical operators `||=`, `&&=` and `??=` count. A compound operator such as `+=` converts the old value, and `valueOf` can run code. The same operator rule applies to `exports.foo`. Before this change, the analyzer also gave `PureCjs` to `exports.foo += 1`, but a probe of that form kept its effect through another rule. The verdict does not depend on `treeshake.commonjs`, as for `exports.foo = …`. Thus `commonjs: false` turns off the rule, but a bare `import` of a module that only writes `module.exports` still goes away. An included CommonJS module keeps all its statements with `commonjs: false`, as before.

The verdict has one known cost under `strictExecutionOrder`. Strict order wraps each module and does not change what tree shaking removes. Thus a bare `import` of a module with no side effects goes away, and the module runs at its next `import`. The module can read a value that changed in between, as `module.exports = Date.now()` does. Before this change, the same is true for an ES module and for `exports.foo = …`: a probe gives `[false]` for `export const t = Date.now()` and for `exports.t = Date.now()` with the binding from before this change, where Node gives `[true]`. Now `module.exports = …` gets the same result. A fix belongs to strict order, and it applies to all three forms.

## Decisions that differ from the RFC

- **The place of the union.** See principle 3.
- **`preserveModules`.** The RFC states that rolldown must not remove any export under `preserveModules`. Rolldown already removes an unused export of a non-entry module under `preserveModules` for an `import`. Require tracking follows the same rule. Entries keep every export. Tree shaking runs before chunking, and its only `preserveModules` step, `preserve_reexported_interfaces`, follows `import` chains. Thus `preserveModules` cannot change what a `require()` read keeps, and no fixture needs a `preserveModules` variant.
- **The `let` and `var` cells.** The RFC says the option closes the five `require-let-member` cells of its gap table. It closes three: `exports.a = …`, the `__esModule` flag and an ESM source. The other two rows, `module.exports.a = …` and `tsc` output, fail through `import` too, because of the `module` rule and the single-write rule.
- **The `es-toolkit` barrel.** The RFC says that the removal of a `require()` statement closes this case. It does not: see [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable).

## RFC parts marked unreasonable

Each mark quotes the RFC, so a review can search `.claude/target.md` for the text.

### "This step closes the `es-toolkit` case"

- **RFC text.** "This step closes the `es-toolkit` case, and webpack still misses this case." (target.md:355, and again at target.md:866.) The step is the removal of a statement that holds a `require()` call. The section "Optimization: a resolved require call is not a side effect" gives the condition: "Every other part of the statement is removable."
- **Reason.** Each line of the barrel reads a property of a `require()` result: `exports.chunk = require_chunk.chunk` in `es-toolkit`, or `exports.b = require('./b.cjs').b` in the reduced example. Under the default `propertyReadSideEffects`, that read is a side effect, because a getter can run code. Thus the condition is false for each line, and the step removes no line of the barrel.
- **What the code does.** The `require()` rule of principle 8 removes a statement only when the statement has no other side effect. A line with a named read stays, and so does its leaf module, with or without `requireUsage`. Part 2 of [the barrel optimization](#the-barrel-optimization) is still open. With `propertyReadSideEffects: false`, both barrel shapes of the RFC lose their unread lines and leaves, and the output is the RFC's "Optimal output".
- **Test.** In `tree_shaking/commonjs_unused_require/aws.cjs`, `exports.S3 = require('./s3.cjs')` goes, and `exports.EC2 = require('./ec2.cjs').EC2` stays with `ec2.cjs`. `test_resolved_require_calls` in `stmt_eval_analyzer/mod.rs` checks a named read with both values of `propertyReadSideEffects`.

### "side-effect free by the rules rolldown already applies to an ESM dependency"

- **RFC text.** "2. The target module is side-effect free by the rules rolldown already applies to an ESM dependency (`include_side_effectful_dependencies`)." and "Condition 2 is the question rolldown already answers for an `import`." (target.md:364 and target.md:366, and again at target.md:875 and target.md:877.) The section "Optimization: a resolved require call is not a side effect" gives this as the second condition for the removal of a statement with a `require()` call.
- **Reason.** The condition is not enough for a `require()` call. An `import` is hoisted, and without `strictExecutionOrder` the module order keeps the place of the module when a bare `import` goes away. A `require()` call is a call: the module runs at the first call. When rolldown removes that call, the module runs at the next call, and a module with no side effects can read a value that changed in between. Before the check, `require('./late.cjs'); globalThis.lateGlobal = 1; require('./late.cjs').isSet` gave `true` for `exports.isSet = typeof lateGlobal !== 'undefined'`, and Node gives `false`. A live binding, `Date.now()` and a cycle gave wrong values in the same way.
- **What the code does.** The rule also needs the ownership check of principle 8: no other code can run the required modules. Then the removal runs no module at all.
- **Test.** In `tree_shaking/commonjs_unused_require/consumer.cjs`, the `late.cjs`, `owner.cjs` and `cycle_a.cjs` calls stay, and `main.js` checks `late=false`, `shared=false` and `cycle={}`. `main.js` also checks that the bare `import` of `verdict.cjs` stays (`verdict=false`). `var tree = require('./tree.cjs')` goes with `tree.cjs` and `tree_leaf.cjs`. Without the check, the four values are `true`, `true`, `{"a":1}` and `true`.

## Fixes of the default behavior

Seven fixes in this change also change the output with the default options. All seven are bugs. Before fixes 1 to 3, the output read an export that rolldown had removed. Before fixes 4 to 7, the output lost code with side effects, or it ran code that the source skips. They can ship apart from the option.

1. **The re-export exemption.** For a module with `module.exports = require('./a.js')`, the bailout check exempted every `require()` record of the module. Now it exempts only the re-export record. Before, `const other = require('./other.js'); globalThis.x = other.keep;` in such a module lost `keep`. The `cjs_reexport` fixture tests this with its `require-usage-off` variant (`commonjs: true`).
2. **A top-level `this` of a CommonJS module.** That `this` is the exports object, but the scanner did not count a read through it. Before, `exports.method = () => this.other` lost `other`. Now `this.foo` counts as a read of `foo`, and `this && …` counts as a test only, as in the `tsc` helper `(this && this.__importDefault) || …`. Any other use sets `UnknownExportsRead`, which stops CommonJS tree shaking for the module. The `commonjs_top_level_this` fixture tests this.
3. **A write of `exports.__proto__`, and a write with a regex key.** The scanner counted `exports.__proto__ = …` as a write of an export named `__proto__`. That write sets the prototype of the exports object, so a name with no own export can have an inherited value. Before, `exports.__proto__ = { get inherited() { return this.other; } }` with `import { inherited }` lost the write and `other`, and `inherited` was `undefined`. The scanner also counted `exports[/a/ig] = …` as a write of `'/a/ig'`, but the key is `'/a/gi'`, and rolldown removed the write. Now both writes count as computed writes, which stop CommonJS tree shaking for the module. The `bailouts` fixture tests the `__proto__` write through `import` and `require()`, and the regex write through `require()`.
4. **A CommonJS export write stopped the analysis of a statement.** The analyzer stops its walk over a block, a `switch`, the declarators of `using` or the arguments of a pure call at the first side effect. It also stopped at an `exports.foo = …` write (`PureCjs`), which the module verdict does not count. Thus a later side effect in the same statement was lost. Before, `if (cond) { exports.a = 1; sideEffect(); }` gave its module no side effects, and a bare `import` of the module removed `sideEffect()`. Now only an unknown side effect stops a walk.
5. **A `return` inside another statement.** The analyzer judged each `return` by its argument only. A `return` inside an `if` or a block can skip the rest of the module body, so the removal of that statement runs code that the source skips. Before, `if (typeof window === 'undefined') { return; }` went away, and the code after it ran in Node. Now such a `return` is a side effect. A `return` directly in the module body keeps the old rule: the dead code elimination before the scan removes the statements after it, and an ES module cannot have such a `return`.
6. **A CommonJS export write in an ES module.** In an ES module, `exports` and `module` are globals, so `exports.foo = 1` writes a property of a global. The scanner gave that write `PureCjs`, which the module verdict does not count. Before, a bare `import` of a module with `exports.foo = 1; export {};` removed the write. Now the write is an unknown side effect, and the module is order-sensitive. `cross_module_optimization` analyzes some statements again, and it applies the same rule. Rolldown still warns with `COMMONJS_VARIABLE_IN_ESM`.
7. **A setter on the prototype of the exports object.** The analyzer gave `exports.__proto__ = …` the verdict `PureCjs`, which the module verdict does not count. That write sets the prototype, and a setter of the prototype runs for a later `exports.foo = …` write. Before, a bare `import` of a module with `exports.__proto__ = { set foo(v) { effect(); } }; exports.foo = 1;` removed the module, and `effect()` did not run. Now `exports.__proto__ = …` and `exports['__proto__'] = …` are unknown side effects. Fix 3 is about the same write, but it changes the export names, not the side effects.

A probe with the binding from before this change showed bugs 4, 5, 6 and 7 with the default options. The `commonjs_unused_require` fixture tests fixes 4, 5, 6 and 7, and fix 6 also through `cross_module_optimization`. Each of these bugs also gave the `require()` rule a wrong verdict: without the fix, the rule removed the `require()` of such a module too.

## Smaller default output

The `require()` rule and the `module.exports = …` verdict of principle 8 also change the output with the default options. They remove only code that has no side effects, so they are not fixes. They change the snapshots of 10 fixtures with no change of input. Before the ownership check, they changed 27. 12 more fixtures test a `require()` call of a module with no side effects for another feature. Each of these modules got a side effect, so that the call stays (see [implementation.md](./implementation.md#adapted-fixtures)).

On real `aws-sdk` bundles, the rule removes 0 B. The probe used `aws-sdk@2.1438.0` and `@aws-sdk/client-sts@3.391.0` in four cases, with and without `requireUsage`. The `aws-sdk` v2 clients write to shared objects, and `xml2js` puts each module body in a CoffeeScript IIFE (see [Other questions](#other-questions)).

## Unresolved Questions

### The barrel optimization

The RFC section "Optimization: a resolved require call is not a side effect" removes a statement whose only effect is a `require()` call of a side-effect-free module. The `require()` rule of principle 8 does that, but the `es-toolkit` barrel of the RFC stays open (see [the Unreasonable mark](#this-step-closes-the-es-toolkit-case)).

Input:

```js
// index.js, entry: import { a } from './index.js'
const require_a = require('./a.js');
const require_b = require('./b.js');
exports.a = require_a.a;
exports.b = require_b.b;
exports.c = require('./c.js').c;
```

With the default `propertyReadSideEffects`, all three leaves stay, with or without `requireUsage`. The optimization needs three parts:

1. A resolved `require()` of a side-effect-free module is not a side effect. The `require()` rule does this.
2. A named read of a `require()` result of such a module is not a side effect. **Open.** Under the default `propertyReadSideEffects`, `require_b.b` is a side effect. `propertyReadSideEffects: false` gives this part for all reads, at the risk of the user.
3. A new verdict of each module after parts 1 and 2, along the `require()` edges. The `require()` rule does this: the module verdict does not count a marked statement, and `determine_side_effects` adds the side effects of the required modules. A cycle with no side-effectful member gets no side effects, because no code in it has an effect.

For part 2, an `exports.foo = …` write makes a data property, not a getter. An open soundness question: `tsc` writes a re-export as `Object.defineProperty(exports, 'x', { enumerable: true, get: … })`, and a getter can run code when code reads it.

### A method call through `import * as lib` of a CommonJS module

This bug exists with the default options, and this change does not fix it. `lib.method()` passes the `__toESM` object as `this`, but the `import` path does not apply the `this` rule of principle 5. Thus `exports.method = function () { return this.other; }` loses `other`, and the call returns `undefined`. A fix needs the `NeverReadsThis` facade flags without the option, and the call information in the member-expression resolution of the `import` path.

### Other questions

- Which plugins assume that a `require()` result has every key? This RFC question is still open. The risk stays small while the option defaults to `false`.
- Should a write through a binding join `written_cjs_exports`? See principle 4.
- **The dead code elimination before the scan drops some conversions.** For an unused declaration such as `var k = require('./a') < 1`, it keeps only the parts that oxc counts as side effects, here `require('./a')`. Thus the conversion of the comparison is lost, also with `treeshake.commonjs: false`. A probe showed the same for `==`, a computed key, `[value] + ''` and `class extends value {}`. This change does not touch that pass.
- **A CommonJS module body in an IIFE.** CoffeeScript output, for example `xml2js@0.5.0` and `xmlbuilder@11.0.1`, puts the whole module body in `(function () { … }).call(this);`. The `exports.foo = …` writes are then inside a function, so CommonJS tree shaking keeps every export. The body is one statement with unknown side effects, so the `require()` rule cannot remove a `require()` call in it either. An unwrap of such an IIFE before the scan is not enough:
  - A small copy of the `xml2js` shape, with leaves that have no side effects: without the IIFE, and with `requireUsage` and `propertyReadSideEffects: false`, the unread `exports.Builder = builder.Builder` and `builder.js` go away. With the IIFE, both stay with every option.
  - The real packages, used as `aws-sdk/lib/xml/node_parser.js` uses them, with all 45 files unwrapped by hand: `builder.js` and `xmlbuilder` stay with every option. The minified output is 960 B (1 %) smaller, only because the wrapper text goes.
  - Three patterns of these files stay a side effect, also with `requireUsage` and `propertyReadSideEffects: false`: a write to `X.prototype.m` in a class IIFE, a call of the `extend(child, parent)` helper, and `module.exports.foo = …` (`xmlbuilder/lib/Utility.js`). On a bare import, 37 of the 45 unwrapped files keep code. The probe did not find the reason for each of them.

  Thus the unwrap is not part of this change. A gain needs the unwrap, these three patterns and part 2 of the barrel optimization together.

## Related

- [implementation.md](./implementation.md) — the machinery that realizes this
- [`../linking/reference-needed-symbols/implementation.md`](../linking/reference-needed-symbols/implementation.md) — the `Require` arm that references the namespace object, and `retain_forwarding_declarations`
