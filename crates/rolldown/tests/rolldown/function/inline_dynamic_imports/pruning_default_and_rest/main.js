export function load() {
  return import('./target.js').then(({ missing = 'MISSING', live, ...rest }) => [
    missing,
    live,
    rest.dead,
  ]);
}
