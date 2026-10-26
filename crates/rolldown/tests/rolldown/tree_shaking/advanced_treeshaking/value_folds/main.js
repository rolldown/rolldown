globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const hasProperty = (self, property) => typeof self === 'function';
const isDateTime = (u) => hasProperty(u, 'DEAD_property');

const negate = (value) => !value;

const flags = { debug: false, name: 'DEAD_flags' };
const mode = 'DEAD_mode';

export function main() {
  return [
    isDateTime('DEAD_argument'),
    negate('DEAD_negated'),
    flags.debug === true,
    mode === 'DEAD_mode',
  ];
}
