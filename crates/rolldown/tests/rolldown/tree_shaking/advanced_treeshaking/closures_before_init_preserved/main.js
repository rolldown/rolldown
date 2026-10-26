globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
// The alias hides the callback from the `try` rule, so the walk of the callback checks it.
const attempt = (name, run) => {
  const call = run;
  try {
    call();
  } catch (error) {
    log(`${name}: ${error.name}`);
  }
};

// An alias made before the initialization can call the closure early.
attempt('LIVE_alias', () => {
  const get = () => flag;
  const alias = get;
  if (alias()) log('never');
  const flag = false;
});

// A spread runs the getters of the object.
attempt('LIVE_spread', () => {
  const holder = {
    get flag() {
      return flag;
    },
  };
  if ({ ...holder }.flag) log('never');
  const flag = false;
});

// Static code of a class can call its methods while the class is defined.
attempt('LIVE_static_block', () => {
  class C {
    static get() {
      return flag;
    }
    static {
      if (C.get()) log('never');
    }
  }
  const flag = false;
});

// A class that extends the class reads it early.
attempt('LIVE_extends', () => {
  class C {
    static get() {
      return flag;
    }
  }
  class D extends C {}
  if (D.get()) log('never');
  const flag = false;
});

// A closure that a closure calls early.
attempt('LIVE_mutual', () => {
  const a = () => b();
  const b = () => flag;
  if (a()) log('never');
  const flag = false;
});

// A `var` read before its declaration is `undefined`.
function varEarly() {
  function get() {
    return flag;
  }
  log(`LIVE_var_early: ${get()}`);
  var flag = false;
}
varEarly();

// A `var` in a loop keeps the value of the previous iteration.
function varLoop() {
  for (let i = 0; i < 2; i++) {
    if (i && flag) log('LIVE_var_loop');
    var flag = i === 0;
  }
}
varLoop();

// A second declaration writes the `var` again.
function varRedeclared() {
  var flag = false;
  var flag = true;
  if (flag) log('LIVE_var_redeclared');
}
varRedeclared();

// A top-level closure that a statement calls before the initialization.
const getTop = () => topFlag;
attempt('LIVE_top_closure', () => {
  if (getTop()) log('never');
});
const topFlag = false;

// A top-level class whose static method a statement calls early.
class Top {
  static get() {
    return topClassFlag;
  }
}
attempt('LIVE_top_class', () => {
  if (Top.get()) log('never');
});
const topClassFlag = false;

export const done = true;
