exports.parse = exports.decode = decode;
exports.stringify = exports.encode = function () {
  return 'unused';
};
exports.text = 'ok';
exports.extra = 'unused';

function decode() {
  return this.text;
}
