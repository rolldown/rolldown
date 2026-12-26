exports.n = 1;
Object.defineProperties(exports, {
  port: {
    set(value) {
      this.n = value;
    },
  },
});
exports.go = function (value) {
  this.port = value;
};
