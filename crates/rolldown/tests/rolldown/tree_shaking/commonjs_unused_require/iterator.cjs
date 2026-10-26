module.exports = {
  *[Symbol.iterator]() {
    (globalThis.log ||= []).push('iterator');
    yield 1;
  },
};
