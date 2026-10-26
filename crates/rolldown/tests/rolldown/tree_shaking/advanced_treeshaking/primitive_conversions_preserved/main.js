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
(123).toString({
  valueOf() {
    log('LIVE_radix_object');
    return 10;
  },
});
attempt('LIVE_radix_range', () => (123).toString('37'));
attempt('LIVE_digits_range', () => (123).toFixed(101));
attempt('LIVE_precision_range', () => (123).toPrecision('0'));
attempt('LIVE_repeat_negative', () => 'x'.repeat('-1'));
attempt('LIVE_repeat_infinity', () => 'x'.repeat(Infinity));

export const done = true;
