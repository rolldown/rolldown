// A direct `eval` can read each binding of the module.
export function evalRead() {
  const held = {};
  Object.defineProperty(held, 'x', { value: 'LIVE_eval' });
  Object.defineProperty(held, 'y', { value: 1 });
  return eval('held.x');
}
