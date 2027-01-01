globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

// A read after the `if`, with a block around the declaration. Annex B.3.2.1 hoists `helper` to a
// binding of `withBlock`, initialized to `undefined`, whether or not the branch runs.
let hydrating = false;
function clear_hydrating() {
  hydrating = false;
}
function withBlock() {
  if (hydrating) {
    function helper() {}
    clear_hydrating();
  }
  let result;
  try {
    result = String(helper);
  } catch (e) {
    result = e.constructor.name;
  }
  return result;
}
log(`withBlock_${withBlock()}`);

// A bare function declaration as the whole consequent, no block: Annex B.3.3 wraps it in an
// implicit block first, a step that can shift which scope a same-named binding elsewhere already
// occupies (see collect::var_bindings and is_hoistable_fn_decl). Left as a known, narrower gap
// rather than risk a rewrite that is invalid syntax in some other case with the same bare shape.
// A build with the option off correctly gives `undefined` here; this one throws instead, a
// regression against that baseline this fix does not close, not against plain Node.
let hydrating2 = false;
function clear_hydrating2() {
  hydrating2 = false;
}
function noBlock() {
  if (hydrating2)
    function bare() {
      clear_hydrating2();
    }
  let result;
  try {
    result = String(bare);
  } catch (e) {
    result = e.constructor.name;
  }
  return result;
}
log(`noBlock_${noBlock()}`);

// The declaration next to a `var` in the same branch: both get hoisted the same way.
let hydrating3 = false;
function clear_hydrating3() {
  hydrating3 = false;
}
function mixed() {
  if (hydrating3) {
    var kept = 'NEVER_kept';
    function mixedFn() {}
    clear_hydrating3();
  }
  let result;
  try {
    result = String(mixedFn);
  } catch (e) {
    result = e.constructor.name;
  }
  return `${kept}_${result}`;
}
log(`mixed_${mixed()}`);

// A declaration that no included code outside the branch reads: it stays fully gone, the same
// as an unused `var` (see `dead_branch_var`). No `var neverRead;` should appear in the output.
// The branch reads its own declaration too (`globalThis.touch`), so a build with the option off
// cannot tell the branch is dead and keeps the declaration; only the option's optimistic fixpoint
// can prove `hydrating4` is always false and drop it, so this exercises the same `is_var_kept`
// check as `withBlock`, just on the other branch of it.
let hydrating4 = false;
function clear_hydrating4() {
  hydrating4 = false;
}
function unused() {
  if (hydrating4) {
    function DEAD_neverRead() {}
    globalThis.touch = DEAD_neverRead;
    clear_hydrating4();
  }
  return 'unused_done';
}
log(unused());

// Annex B does not cover `async` or generator declarations (they are excluded from B.3.2.1), so
// a read of their name after the `if` is a genuine unresolved reference and throws, the same with
// the option on or off. The branch also reads its own declarations, for the same reason as the
// `unused` case above, so this exercises `is_hoistable_fn_decl`'s own `async`/generator check
// rather than relying on the declarations already being gone before that check runs.
let hydrating5 = false;
function clear_hydrating5() {
  hydrating5 = false;
}
function asyncGen() {
  if (hydrating5) {
    async function asyncFn() {}
    function* genFn() {}
    globalThis.touch = [asyncFn, genFn];
    clear_hydrating5();
  }
  let asyncResult;
  try {
    asyncResult = String(asyncFn);
  } catch (e) {
    asyncResult = e.constructor.name;
  }
  let genResult;
  try {
    genResult = String(genFn);
  } catch (e) {
    genResult = e.constructor.name;
  }
  return `${asyncResult}_${genResult}`;
}
log(`asyncGen_${asyncGen()}`);

// A function declaration whose Annex B binding's scope has an intervening `let` of the same
// name: rewriting it as `var f;` in place of the removed branch would conflict with that `let`
// (an early error) even though the implicit Annex B binding itself would not. `is_hoistable_fn_decl`
// must decline to hoist here, matching what a build with the option off does: neither can prove
// the branch dead with a rewrite that stays valid, so both throw the same as plain Node does.
let hydrating6 = false;
function clear_hydrating6() {
  hydrating6 = false;
}
function lexicalConflict() {
  for (let conflictFn = 0; conflictFn < 1; conflictFn++) {
    if (hydrating6) {
      function conflictFn() {}
      clear_hydrating6();
    }
  }
  let result;
  try {
    result = String(conflictFn);
  } catch (e) {
    result = e.constructor.name;
  }
  return result;
}
log(`lexicalConflict_${lexicalConflict()}`);

// Annex B.3.4 permits a `var` matching a simple (non-destructured) `catch` parameter of the same
// name, unlike the general lexical-conflict case above, but `is_hoistable_fn_decl` does not know
// that exception and declines here too. A known, narrower gap: a build with the option off
// correctly gives `undefined`; this one throws, never invalid syntax, but not the right value.
let hydrating7 = false;
function clear_hydrating7() {
  hydrating7 = false;
}
function catchParam() {
  try {
    throw 1;
  } catch (conflictFn) {
    if (hydrating7) {
      function conflictFn() {}
      clear_hydrating7();
    }
  }
  let result;
  try {
    result = String(conflictFn);
  } catch (e) {
    result = e.constructor.name;
  }
  return result;
}
log(`catchParam_${catchParam()}`);

// Two declarations of the same name in separate dead branches of the same function: oxc resolves
// both to one symbol, so `is_hoistable_fn_decl` runs once per declaration's own position, not
// once per symbol. The first position conflicts with the loop's own `let`; the second, on its
// own, would not. A known, narrower gap: a build with the option off correctly gives `undefined`;
// declining for the conflicting position currently also drops the safe one, so this throws
// instead, rather than keeping the binding from whichever position is safe.
let hydrating8 = false;
function clear_hydrating8() {
  hydrating8 = false;
}
function dualDecl() {
  for (let conflictFn2 = 0; conflictFn2 < 1; conflictFn2++) {
    if (hydrating8) {
      function conflictFn2() {}
      clear_hydrating8();
    }
  }
  if (hydrating8) {
    function conflictFn2() {}
    clear_hydrating8();
  }
  let result;
  try {
    result = String(conflictFn2);
  } catch (e) {
    result = e.constructor.name;
  }
  return result;
}
log(`dualDecl_${dualDecl()}`);

// The declaration nested inside a `try` that is itself the whole, unbraced consequent of the
// `if`: `var_bindings`'s `visit_body` must not carry a "bare body" marker down into the `try`'s
// own, separately braced block, or it wrongly declines this one too, on the same terms as a bare
// declaration directly in the `if`'s own body.
let hydrating9 = false;
function clear_hydrating9() {
  hydrating9 = false;
}
function tryWrapped() {
  if (hydrating9)
    try {
      function tryFn() {}
      clear_hydrating9();
    } catch {
      // unreached
    }
  let result;
  try {
    result = String(tryFn);
  } catch (e) {
    result = e.constructor.name;
  }
  return result;
}
log(`tryWrapped_${tryWrapped()}`);
