const DEAD_codes = new Uint8Array(128);
for (let i = 65; i <= 90; i++) DEAD_codes[i] = DEAD_codes[i + 32] = 3;
DEAD_codes[58] = DEAD_codes[95] = 3;
for (let i = 48; i < 58; ++i) {
  DEAD_codes[i] = 2;
}

export function main() {
  new Uint8Array(['DEAD_uint8']);
  new Float64Array([1, 'DEAD_float64']);
  new Int32Array(4);
  new Uint16Array();
  return 1;
}
