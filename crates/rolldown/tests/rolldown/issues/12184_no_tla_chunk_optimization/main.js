import * as ns from './counter.js';

export const staticNamespace = ns;

export function loadCounter() {
  return import('./counter.js');
}
