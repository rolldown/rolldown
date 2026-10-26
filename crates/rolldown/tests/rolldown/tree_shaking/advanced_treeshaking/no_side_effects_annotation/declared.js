/* #__NO_SIDE_EFFECTS__ */
export function declared() {
  globalThis.log.push('DEAD_declared');
  return [];
}
