globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const sum = (a, b) => a + b;

export function main() {
  ['DEAD_reduce_shared', 1].reduce(sum, '');
  [1, 2].reduce(sum, 0);
  ['DEAD_reduce_default'].reduce((a = '', x) => a + x, '');
  return 1;
}
