export const withOnRejected = () =>
  import('./lib.js').then(
    (m = {}) => m.foo,
    () => 'fallback',
  );

export const throwing = () =>
  import('./lib.js').then(async function (m) {
    await null;
    throw new Error(m.bar);
  });

export const throwingWithOnRejected = () =>
  import('./lib.js').then(
    (m) => {
      throw new Error(m.bar);
    },
    () => 'fallback',
  );

export const redeclared = () =>
  import('./other.js').then((m) => {
    var m;
    return m.value;
  });

export const extraDefault = () => import('./other.js').then((m, extra = fail()) => m.value);

export const extraPattern = () => import('./other.js').then((m, { length }) => m.value);

export const generator = () =>
  import('./other.js').then(function* (m) {
    yield m.value;
  });

export const nestedPattern = () =>
  import('./lib.js').then(
    ({ missing: { x } }) => x,
    () => 'fallback',
  );

export const nestedDefaultKey = () => import('./lib.js').then(({ default: { title } }) => title);

export const throwingDefault = async () => {
  const { missing = fail() } = await import('./lib.js');
  return missing;
};

let keyReads = 0;
export const getKeyReads = () => keyReads;
export const computedKey = () =>
  import('./other.js').then(({ [(keyReads++, 'value')]: value }) => value);

function fail() {
  throw new Error('default');
}
