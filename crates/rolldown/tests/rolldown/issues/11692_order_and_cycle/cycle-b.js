import { getA } from './cycle-a.js';

globalThis.__issue11692Order.push('cycle-b');
export const b = ['b'].join('');

export function readA() {
  return getA();
}
