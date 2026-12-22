exports.n = 1;
Object.setPrototypeOf(exports, {
  set port(value) {
    this.n = value;
  },
});
exports.go = function (value) {
  this.port = value;
};
