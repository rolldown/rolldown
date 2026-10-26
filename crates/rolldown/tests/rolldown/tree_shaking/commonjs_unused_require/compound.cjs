module.exports = {
  valueOf() {
    (globalThis.log ||= []).push('compound');
    return 0;
  },
};
// `+=` converts the old value, so this module has a side effect.
module.exports += 1;
