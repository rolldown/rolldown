globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import { getLocale, make } from './lib.js';

export function main() {
  const locale = getLocale();
  if (locale === 'en') return 1;
  log('DEAD_unreachable');
  return 2;
}

export function patterns() {
  const { value } = make();
  const [first] = [make()];
  let later;
  const unused = 'DEAD_unused_const';
  return 1;
}

export function nested(flag) {
  if (flag) {
    const inner = make();
    return 1;
  }
  switch (flag) {
    case 0:
      const inCase = 'DEAD_case';
      return 2;
  }
  return 3;
}
