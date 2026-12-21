exports.n = 1;
exports.sum = 1;
exports.logical = null;
exports.destructured = 1;
exports.removed = 1;
exports.iterated = 1;
exports.arrow = 1;
exports.topLevel = 1;
exports.stable = 1;

this.topLevel = 2;

exports.inc = function () {
  this.n++;
  this.sum += 2;
  this.logical ??= 3;
  [this.destructured] = [2];
  delete this.removed;
  for (this.iterated of [4]) {
  }
  (() => this.arrow++)();
};

exports.Counter = class {
  constructor() {
    this.stable = 2;
  }
};
