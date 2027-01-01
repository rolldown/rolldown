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
function named() {}
attempt('LIVE_read_only_key', () => {
  for (const key of ['name']) named[key] = 1;
});

function keyed() {}
attempt('LIVE_reassigned_key', () => {
  for (let key of ['a']) {
    key = 'length';
    keyed[key] = 1;
  }
});

function converted() {}
const objectKey = {
  toString() {
    log('LIVE_to_string');
    return 'k';
  },
};
for (const key of [objectKey]) converted[key] = 1;

for (const key of ['skip', objectKey]) {
  if (key === 'skip') continue;
  const label = `on${key}`;
}

const iterable = {
  *[Symbol.iterator]() {
    log('LIVE_user_iterator');
  },
};
for (const value of iterable) {
}

const shared = [1];
globalThis.shared = shared;
globalThis.shared[Symbol.iterator] = function* () {
  log('LIVE_escaped_iterator');
};
for (const value of shared) {
}

export const done = true;
