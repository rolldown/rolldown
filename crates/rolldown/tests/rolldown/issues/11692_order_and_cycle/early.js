globalThis.__issue11692Order.push('early');

export function deadHeavy() {
  return import('./heavy.js');
}

export function deadCycle() {
  return import('./cycle-b.js');
}
