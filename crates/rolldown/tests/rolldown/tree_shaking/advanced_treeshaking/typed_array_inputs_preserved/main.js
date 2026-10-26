globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
// The alias hides the callback from the `try` rule, so the walk of the callback checks it.
const attempt = (name, run) => {
  const call = run;
  try {
    call();
  } catch (error) {
    log(`${name}: ${error.name}`);
  }
};
attempt('LIVE_negative', () => new Uint8Array(-1));
attempt('LIVE_buffer_range', () => new Uint8Array(new ArrayBuffer(4), 1, 4));
attempt('LIVE_buffer_size', () => new Uint16Array(new ArrayBuffer(3)));
attempt('LIVE_buffer_offset', () => new Uint16Array(new ArrayBuffer(4), 1));
attempt('LIVE_bigint_from_number', () => new BigInt64Array([1]));
attempt('LIVE_content_type', () => new Uint8Array(new BigInt64Array(1)));
new Uint8Array({
  length: {
    valueOf() {
      log('LIVE_length');
      return 1;
    },
  },
});
new Uint8Array([
  {
    valueOf() {
      log('LIVE_element');
      return 1;
    },
  },
]);
new Uint8Array(2, log('LIVE_extra_argument'));

export const done = true;
