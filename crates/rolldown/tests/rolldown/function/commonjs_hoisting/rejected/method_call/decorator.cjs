const keep = (method) => method;
exports.read = function () {
  let seen;
  class Probe {
    @(((seen = this), keep))
    method() {}
  }
  return [typeof seen, typeof Probe];
};
