import { b } from './cycle-b.js';

globalThis.__issue11692Order.push('cycle-a');
export const a = `a:${b}`;

export function getA() {
  return a;
}
