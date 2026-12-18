import { a, b } from './lazy.cjs';
export { a, b, a as z };
export let live = 0;
export let zz = 0;
export function update() {
  live++;
  zz++;
}
