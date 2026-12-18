import { a, b } from './lazy.cjs';
export { a, b, a as z };
export const __proto__ = 42;
export let live = 0;
export let zz = 0;
export function update() {
  live++;
  zz++;
}
