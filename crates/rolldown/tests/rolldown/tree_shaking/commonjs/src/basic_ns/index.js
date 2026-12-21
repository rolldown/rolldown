exports.a = 'basic-a';
exports.b = 'basic-unused';
exports.Parser = function Parser(port) {
  if (!(this instanceof Parser)) return new Parser(port);
  this.port = port;
};
exports.port = 'unused-port';
exports.iterator = typeof Symbol === 'function' ? Symbol.iterator : '@@iterator';
