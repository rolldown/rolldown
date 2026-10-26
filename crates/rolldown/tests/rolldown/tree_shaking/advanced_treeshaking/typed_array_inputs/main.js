globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  new Uint8Array('2', 'DEAD_string');
  new Uint8Array(2.5, 'DEAD_fraction');
  new Uint8Array(NaN, 'DEAD_nan');
  new Uint8Array(-0.5, 'DEAD_negative_fraction');
  new Uint8Array(65537, 'DEAD_large');
  new Uint8Array(new ArrayBuffer(4), 0, 2, 'DEAD_buffer');
  new Uint8Array({ 0: 1, length: 1, tag: 'DEAD_array_like' });
  new Uint8Array(new Uint8Array([1]), 'DEAD_copy');
  new Uint8Array([...[1], 'DEAD_spread']);
  return 1;
}
