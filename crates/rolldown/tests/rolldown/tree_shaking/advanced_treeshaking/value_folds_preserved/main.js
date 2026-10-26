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
log(`LIVE_effect: ${(log('LIVE_operand'), 1) === 1}`);

const isString = (x) => typeof x === 'string';
isString(1);
globalThis.isString = isString;
log(`LIVE_escaped: ${globalThis.isString('a')}`);

let state = 'a';
const isA = () => state === 'a';
log(`LIVE_before: ${isA()}`);
state = 'b';
log(`LIVE_after: ${isA()}`);

const readLate = () => !late;
attempt('LIVE_tdz', () => readLate());
const late = 1;

export const done = true;
