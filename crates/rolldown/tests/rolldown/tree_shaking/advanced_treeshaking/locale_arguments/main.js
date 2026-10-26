globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
export function main() {
  'DEAD_locale_options'.localeCompare('x', 'en', { sensitivity: 'base' });
  'DEAD_locale_tag'.toLocaleLowerCase('en-US-u-ca-gregory');
  'DEAD_locale_list'.toLocaleUpperCase(['en', 'fr']);
  'DEAD_locale_empty'.toLocaleLowerCase([]);
  return 1;
}
