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
function initEffect() {
  const value = log('LIVE_init_effect');
}
initEffect();

function read() {
  const value = 'LIVE_read';
  log(value);
}
read();

function write() {
  let value;
  value = 'unused';
  log('LIVE_write');
}
write();

function closure() {
  const value = 'LIVE_closure';
  const get = () => value;
  log(get());
}
closure();

function directEval() {
  const value = 'LIVE_eval';
  log(eval('value'));
}
directEval();

attempt('LIVE_throwing_init', () => {
  const value = null.x;
});

function getter() {
  const { value } = {
    get value() {
      log('LIVE_getter');
      return 1;
    },
  };
}
getter();

export const done = true;
