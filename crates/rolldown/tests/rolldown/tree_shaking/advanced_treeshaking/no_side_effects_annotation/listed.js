/* #__NO_SIDE_EFFECTS__ */
function listed() {
  globalThis.log.push('DEAD_listed');
  return [];
}

export { listed };
