globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const written = [1];
written[0] = {
  valueOf() {
    log('LIVE_write');
    return 1;
  },
};
written.map((x) => +x);

const pushed = [];
pushed.push({
  valueOf() {
    log('LIVE_push');
    return 1;
  },
});
pushed.map((x) => +x);

const iterable = {
  *[Symbol.iterator]() {
    log('LIVE_iterator');
    yield 1;
  },
};
[...iterable, 2].map((x) => +x);

const sparse = [1];
sparse[3] = 2;
log(`LIVE_length: ${sparse.length}`);

const shrunk = [1, 2];
shrunk.length = 1;
log(`LIVE_shrunk: ${shrunk[1]}`);

export const done = true;
