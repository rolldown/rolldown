exports.key = 'get';
var Computed = class {
  [this.key]() {
    return 3;
  }
};
exports.Computed = Computed;
