globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  [[['DEAD_flat_two']]].flat(2);
  [[['DEAD_flat_infinity']]].flat(Infinity);
  [['DEAD_flat_string']].flat('1');
  ['DEAD_concat_object'].concat({ x: 1 });
  ['DEAD_concat_null'].concat({ __proto__: null });
  return 1;
}
