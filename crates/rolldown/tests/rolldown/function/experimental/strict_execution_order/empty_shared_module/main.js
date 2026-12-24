export function load(name) {
  return name === 'a' ? import('./a.js') : import('./b.js');
}
