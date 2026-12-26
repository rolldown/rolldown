exports.getPort = getPort;
exports.port = 8080;
exports.table = 'unused alias';
exports.update = function () {};
exports.install = function (fn) {
  this.update = fn;
};

function getPort() {
  return () => this.port;
}
