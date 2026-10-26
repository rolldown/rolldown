globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import * as Lib from './lib.js';

const Proto = {
  kind: 'DEAD_proto',
  [Lib.inspect]() {
    return this.toString();
  },
};
const ProtoA = { ...Proto, tag: 'DEAD_a' };
const ProtoB = { ...Proto, tag: 'DEAD_b' };

const keyed = { [Lib.plain]: 'DEAD_plain' };
const local = Symbol.for('DEAD_local');
const nested = { [Symbol.for('DEAD_nested')]: 'DEAD_nested_value' };

export const done = true;
