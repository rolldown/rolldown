globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
/x/.test('x', log('LIVE_test_argument'));
'x'.trim(log('LIVE_trim_argument'));
['x'].join(',', log('LIVE_join_argument'));
'x'.slice({
  valueOf() {
    log('LIVE_slice_start');
    return 0;
  },
});
/x/.test({
  toString() {
    log('LIVE_test_string');
    return 'x';
  },
});

export const done = true;
