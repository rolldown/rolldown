globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

// The module waits, so its closures run only after the module finished.
await Promise.resolve();
const getTop = () => topFlag;
const topFlag = false;
export function top() {
  if (getTop()) log('DEAD_tla');
  return 1;
}

// A closure that a `const` or a `let` holds, also through an alias or a destructuring pattern.
export function main() {
  const get = () => flag;
  const flag = false;
  if (get()) log('DEAD_const');
  const getLet = function () {
    return flagLet;
  };
  let flagLet = false;
  if (getLet()) log('DEAD_let');
  const getProperty = () => obj.flag;
  const obj = { flag: false };
  if (getProperty()) log('DEAD_object');
  const getDestructured = () => destructured;
  const { destructured } = { destructured: false };
  if (getDestructured()) log('DEAD_destructure');
  const alias = get;
  if (alias()) log('DEAD_alias');
  return 1;
}

// A static method of a class and a getter of an object literal.
export function methods() {
  class C {
    static get() {
      return flag;
    }
  }
  const holder = {
    get flag() {
      return flag;
    },
  };
  const flag = false;
  if (C.get()) log('DEAD_class');
  if (holder.flag) log('DEAD_getter');
  return 1;
}

// A closure that another closure calls, and a closure that a function returns.
export function nested() {
  const a = () => b();
  const b = () => false;
  if (a()) log('DEAD_mutual');
  function factory() {
    const get = () => flag;
    const flag = false;
    return get;
  }
  if (factory()()) log('DEAD_return');
  return 1;
}

// A `var` directly in a function body gets its value one time in each call.
export function vars() {
  function get() {
    return flag;
  }
  var flag = false;
  if (get()) log('DEAD_var');
  var { destructured } = { destructured: false };
  if (destructured) log('DEAD_var_destructure');
  return 1;
}
