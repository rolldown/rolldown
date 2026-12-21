function Server(port) {
  this.port = port;
}
exports.Server = Server;
exports.port = 'unused port';

if (typeof process === 'object') {
  exports.warn = function (message) {
    return 'w:' + message;
  };
}
