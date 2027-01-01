globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const hasProperty = (self, property) => typeof self === 'function';
const isDateTime = (u) => hasProperty(u, 'DEAD_property');

const negate = (value) => !value;

const flags = { debug: false, name: 'DEAD_flags' };
const mode = 'DEAD_mode';

// Only the tests of the conditional run. The unused functions refer to
// each other through the variable that holds the result.
function save() {
  return 'DEAD_save' + selected();
}
const selected = log(1) ? (log(2) ? save : () => 'DEAD_other') : log(3);

export function main() {
  return [
    isDateTime('DEAD_argument'),
    negate('DEAD_negated'),
    flags.debug === true,
    mode === 'DEAD_mode',
    !0,
    !1,
  ];
}
