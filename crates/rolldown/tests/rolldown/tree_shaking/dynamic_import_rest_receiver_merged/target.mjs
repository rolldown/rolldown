import { compute } from './shared.mjs';
export const own = compute(21) + 1;
export const done = import('./lazy.mjs').then((m) => m.lazyValue);
export function get() {
  return Object.keys(this).sort().join(',');
}
