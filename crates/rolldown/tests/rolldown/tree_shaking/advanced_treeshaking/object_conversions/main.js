globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  ['DEAD_sort_return'].sort(() => ({
    valueOf() {
      return 0;
    },
  }));
  [
    {
      toString() {
        return 'DEAD_sort_element';
      },
    },
  ].sort();
  [
    {
      toString() {
        return 'DEAD_join_element';
      },
    },
  ].join();
  return 1;
}
