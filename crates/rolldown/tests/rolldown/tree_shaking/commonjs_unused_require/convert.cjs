module.exports = {
  toString() {
    (globalThis.log ||= []).push('convert');
    return '';
  },
};
