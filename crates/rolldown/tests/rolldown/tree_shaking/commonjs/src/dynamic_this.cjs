var makeGet =
  (this && this.makeGet) ||
  function () {
    return function get(key) {
      return this[key];
    };
  };
exports.get = makeGet();
exports.answer = 42;
