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
attempt('LIVE_class', () => 'x'.match('['));
attempt('LIVE_group', () => 'x'.search('('));
attempt('LIVE_quantifier', () => 'x'.matchAll('a{2,1}'));

export const done = true;
