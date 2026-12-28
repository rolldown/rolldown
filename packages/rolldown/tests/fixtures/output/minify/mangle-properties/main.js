import { _addTax } from './tax.js';

const cart = { _prices: [2, 3], e: 'untouched' };

export async function run() {
  const { total, _currency } = await import('./total.js');
  return [total(cart), _currency, _addTax(1), cart.e];
}
