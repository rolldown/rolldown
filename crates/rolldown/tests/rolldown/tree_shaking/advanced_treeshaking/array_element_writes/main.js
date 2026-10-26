globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const a = [1, 2];
const pushed = ['DEAD_push_element'];
pushed.push(1);
const written = ['DEAD_write_element'];
written[0] = 1;

export function main() {
  [...a, 'DEAD_spread_map'].map((x) => +x);
  [...a, 'DEAD_spread_join'].join();
  pushed.map((x) => +x);
  written.map((x) => +x);
  return 1;
}
