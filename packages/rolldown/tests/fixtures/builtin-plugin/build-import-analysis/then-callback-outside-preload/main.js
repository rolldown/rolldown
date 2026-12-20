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
