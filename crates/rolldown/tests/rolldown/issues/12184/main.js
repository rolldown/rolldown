import * as ns from './counter.js';

export const staticNamespace = ns;
export const dynamicNamespace = await import('./counter.js');

export function loadCounter() {
  return import('./counter.js');
}
