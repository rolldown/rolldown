globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const Proto = {
  tag: 'DEAD_proto',
  pipe() {
    return this.tag;
  },
  [Symbol.for('inspect')]() {
    return this.toString();
  },
};
const ProtoA = { ...Proto, kind: 'DEAD_a' };
const ProtoB = { ...Proto, kind: 'DEAD_b' };

export const done = true;
