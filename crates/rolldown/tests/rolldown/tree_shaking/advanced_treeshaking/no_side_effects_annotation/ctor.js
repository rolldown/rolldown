/* #__NO_SIDE_EFFECTS__ */
function Ctor() {
  globalThis.log.push('DEAD_ctor');
  this.value = 1;
}

export { Ctor };
