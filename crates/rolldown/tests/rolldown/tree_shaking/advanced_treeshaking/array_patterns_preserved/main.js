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
const makeIterable = () => ({
  *[Symbol.iterator]() {
    log('LIVE_user_iterator');
    yield 1;
  },
});
const [fromUser] = makeIterable();

const changed = [1];
Object.defineProperty(changed, Symbol.iterator, {
  value: function* () {
    log('LIVE_changed_iterator');
    yield 1;
  },
});
const getChanged = () => changed;
const [fromChanged] = getChanged();

const escaped = [1];
globalThis.escaped = escaped;
globalThis.escaped[Symbol.iterator] = function* () {
  log('LIVE_escaped_iterator');
  yield 1;
};
const getEscaped = () => escaped;
const [fromEscaped] = getEscaped();

const empty = () => [];
const [withDefault = log('LIVE_default')] = empty();
const nested = () => [null, undefined];
attempt('LIVE_nested_null', () => {
  const [[inner]] = nested();
});
attempt('LIVE_nested_undefined', () => {
  const [, { key }] = nested();
});
const arrayLike = () => ({ 0: 1, length: 1 });
attempt('LIVE_not_iterable', () => {
  const [value] = arrayLike();
});

export const done = true;
