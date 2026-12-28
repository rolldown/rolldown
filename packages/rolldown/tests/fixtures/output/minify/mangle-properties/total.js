import { _addTax } from './tax.js';

export const _currency = 'EUR';

export function total(cart) {
  cart._sum = 0;
  for (const price of cart._prices) cart._sum += _addTax(price);
  return cart._sum;
}
