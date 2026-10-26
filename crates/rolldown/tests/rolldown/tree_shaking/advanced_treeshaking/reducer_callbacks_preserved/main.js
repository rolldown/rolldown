globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const sum = (a, b) => a + b;

[1, 2].reduce((a, x) => {
  log('LIVE_reduce');
  return a + x;
}, 0);

[
  {
    valueOf() {
      log('LIVE_element');
      return 1;
    },
  },
].reduce(sum, 0);

[1].reduce(sum, {
  valueOf() {
    log('LIVE_initial');
    return 0;
  },
});

export const done = true;
