exports.always = { value: 1 };
exports.default = 'own';
if (globalThis.__enable12582) {
  exports.url = 'init';
}
exports.set = function (url) {
  this.url = url;
};
