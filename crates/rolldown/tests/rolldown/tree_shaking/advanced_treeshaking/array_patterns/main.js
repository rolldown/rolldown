globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const pair = [{ value: 1, unused: 'DEAD_pair_property' }, 2];
const [first] = pair;
const [, second] = pair;
const [x, [y], { z }, ...rest] = ['DEAD_x', ['DEAD_y'], { z: 'DEAD_z' }, 'DEAD_rest'];
const [hole = 'DEAD_unused_default'] = [, 1];
const [char] = 'DEAD_string';

export function main() {
  return first.value;
}
