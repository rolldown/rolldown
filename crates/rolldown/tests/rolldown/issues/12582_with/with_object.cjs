exports.default = 'own';
exports.url = {};
exports.connect = function (v) {
  this.url = v;
};
with (
  {
    Object: {
      defineProperty(o) {
        delete o.url;
      },
    },
  }
) {
  Object.defineProperty(exports, 'tag', { value: 1 });
}
