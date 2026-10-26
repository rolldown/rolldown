globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  Object.freeze({ x: 'DEAD_freeze' }, 1);
  (() => {
    function fn() {
      return 'DEAD_freeze_function';
    }
    Object.freeze(fn);
  })();
  Object.values(function () {
    return 'DEAD_values';
  });
  Object.entries(/DEAD_entries/);
  return 1;
}
