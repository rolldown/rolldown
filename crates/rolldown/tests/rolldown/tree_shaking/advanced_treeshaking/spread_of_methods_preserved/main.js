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
const addGetter = (target, name) => {
  Object.defineProperty(target, 'value', {
    enumerable: true,
    get() {
      log(name);
      return 1;
    },
  });
};

const withGetter = {
  get value() {
    log('LIVE_getter');
    return this.other;
  },
  other: 1,
};
const copyGetter = { ...withGetter };

const explicit = {
  install() {
    addGetter(this, 'LIVE_explicit_call');
  },
};
explicit.install();
const copyExplicit = { ...explicit };

const viaCall = {
  install() {
    addGetter(this, 'LIVE_call');
  },
};
const install = viaCall.install;
install.call(viaCall);
const copyCall = { ...viaCall };

const viaString = {
  toString() {
    addGetter(this, 'LIVE_to_string');
    return 'text';
  },
};
log(`LIVE_template: ${viaString}`);
const copyString = { ...viaString };

export const done = true;
