globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  (123).toString('10', 'DEAD_radix');
  (123).toFixed(null, 'DEAD_digits');
  (123).toPrecision(true, 'DEAD_precision');
  (123).toExponential('2', 'DEAD_exponential');
  'DEAD_repeat'.repeat('2');
  return 1;
}
