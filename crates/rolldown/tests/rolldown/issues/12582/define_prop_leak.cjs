exports.default = 'own';
exports.url = {};
exports.connect = function (v) {
  this.url = v;
};
delete Object.defineProperty(module.exports, 'tag', { value: 1 }).url;
