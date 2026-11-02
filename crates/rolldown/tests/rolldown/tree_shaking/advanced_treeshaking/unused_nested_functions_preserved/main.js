import { viaEval } from './eval.js';

globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

// A use before the declaration.
function hoisted() {
  return helper();
  function helper() {
    return 'LIVE_hoisted';
  }
}
log(hoisted());

// A write with no read. Without the declaration, the write throws in strict code.
function writeOnly() {
  function target() {}
  return (target = 'LIVE_write_only');
}
log(writeOnly());

// A use in a class field, which the walker does not walk.
function fromField() {
  function helper() {
    return 'LIVE_field';
  }
  class Holder {
    value = helper();
  }
  return new Holder().value;
}
log(fromField());

// A use in a closure that runs later.
function fromClosure() {
  function helper() {
    return 'LIVE_closure';
  }
  return () => helper();
}
log(fromClosure()());

// A use in `typeof`.
function fromTypeof() {
  function helper() {}
  return `LIVE_typeof_${typeof helper}`;
}
log(fromTypeof());

// A declaration in one `switch` case and a call in a later case.
function fromSwitch(key) {
  switch (key) {
    case 0:
      function helper() {
        return 'LIVE_switch';
      }
    case 1:
      return helper();
  }
}
log(fromSwitch(1));

// A direct `eval` reads the function by name. It is in another module, so it does not change
// the facts of this module.
log(viaEval());

export const done = true;
