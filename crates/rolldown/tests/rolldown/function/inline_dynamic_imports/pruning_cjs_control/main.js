export function load() {
  return import('./target.js').then((ns) => ns.live);
}
