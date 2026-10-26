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
[1, 2].sort(() => ({
  valueOf() {
    log('LIVE_sort');
    return 1;
  },
}));

[
  {
    toString() {
      log('LIVE_join');
      return 'x';
    },
  },
].join();

attempt('LIVE_no_primitive', () => {
  [
    {
      toString() {
        return {};
      },
    },
  ].join();
});

export const done = true;
