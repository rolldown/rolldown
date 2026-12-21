exports.getPort = getPort;
exports.port = 8080;

function getPort() {
  return () => this.port;
}
