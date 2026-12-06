export function deadLazy() {
  return import('./heavy.js');
}

export function deadPartial() {
  return import('./partial.js');
}
