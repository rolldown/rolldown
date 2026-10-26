globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const key = Symbol.for('method');
const target = {
  [key]() {
    log('LIVE_registered_method');
  },
};
target[Symbol.for('method')]();

if (Symbol.for('same') === Symbol.for('same')) log('LIVE_same_symbol');
if (typeof Symbol.for('type') === 'symbol') log('LIVE_typeof');

{
  const Symbol = {
    for(key) {
      log(`LIVE_shadowed_${key}`);
      return key;
    },
  };
  const shadowed = Symbol.for('symbol');
}

export const done = true;
