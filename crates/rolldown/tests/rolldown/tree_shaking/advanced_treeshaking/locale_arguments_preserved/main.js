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
attempt('LIVE_invalid_tag', () => 'x'.toLocaleLowerCase('en_US'));
attempt('LIVE_duplicate_variant', () => 'x'.toLocaleLowerCase('de-1996-1996'));
attempt('LIVE_list_number', () => 'x'.toLocaleUpperCase(['en', 1]));
attempt('LIVE_invalid_option', () => 'x'.localeCompare('y', 'en', { sensitivity: 'bogus' }));
'x'.localeCompare('y', 'en', {
  get usage() {
    log('LIVE_option_getter');
    return 'sort';
  },
});

export const done = true;
