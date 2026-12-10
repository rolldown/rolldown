export function load() {
  return import('./target.js').then((ns) => ns.live);
}

export function readSibling() {
  return import('./sibling.js').then((ns) => ns.read());
}
