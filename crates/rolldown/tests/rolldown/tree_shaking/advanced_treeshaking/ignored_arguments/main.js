globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  /DEAD_test/.test('x', { unused: 1 });
  /DEAD_exec/.exec('x', { unused: 1 });
  'DEAD_trim'.trim({ unused: 1 });
  'DEAD_slice'.slice(0, 1, { unused: 1 });
  'DEAD_upper'.toUpperCase({ unused: 1 });
  'DEAD_includes'.includes('x', 0, { unused: 1 });
  ['DEAD_array_slice'].slice(0, 1, { unused: 1 });
  ['DEAD_index_of'].indexOf('x', 0, { unused: 1 });
  ['DEAD_join'].join(',', { unused: 1 });
  return 1;
}
