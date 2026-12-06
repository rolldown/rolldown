import cjsDep from './cjs-dep.cjs';

export function Heavy() {
  return `cjs:${cjsDep.value}`;
}
