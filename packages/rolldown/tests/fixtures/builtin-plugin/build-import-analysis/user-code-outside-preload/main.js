export const withOnRejected = () =>
  import('./lib.js').then(
    (m = {}) => m.foo,
    () => 'fallback',
  );

export const throwing = () =>
  import('./lib.js').then(async function (m) {
    throw new Error(m.bar);
  });

export const redeclared = () =>
  import('./other.js').then((m) => {
    var m;
    return m.value;
  });

export const nestedPattern = () =>
  import('./lib.js').then(
    ({ missing: { x } }) => x,
    () => 'fallback',
  );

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
