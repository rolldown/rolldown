globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  'DEAD_match'.match('[a-z]+');
  'DEAD_match_all'.matchAll('a*');
  'DEAD_search'.search('(a|b)');
  return 1;
}
