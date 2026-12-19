import { read } from './a.js';
export function label(value) {
  return `[${value}]`;
}
export async function lazy() {
  const ns = await import('./a.js');
  return ns.read === read && ns;
}
