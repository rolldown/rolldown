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
function frozen() {}
Object.freeze(frozen);
attempt('LIVE_frozen_write', () => {
  frozen.x = 1;
});

function read() {}
Object.freeze(read);
log(`LIVE_is_frozen: ${Object.isFrozen(read)}`);

function withGetter() {}
Object.defineProperty(withGetter, 'x', {
  get() {
    log('LIVE_values_getter');
    return 1;
  },
  enumerable: true,
});
Object.values(withGetter);

const re = /x/;
Object.defineProperty(re, 'y', {
  get() {
    log('LIVE_entries_getter');
    return 1;
  },
  enumerable: true,
});
Object.entries(re);

export const done = true;
