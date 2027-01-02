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
  Object.defineProperty(module.exports, 'tag', { value: 1 });
}
