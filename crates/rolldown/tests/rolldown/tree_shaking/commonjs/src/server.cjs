function Server(port) {
  this.port = port;
  this.getPort = function () {
    return this.port;
  };
}
exports.Server = Server;
exports.port = 'unused port';
exports.read = function () {
  return this.port;
};

if (typeof process === 'object') {
  const context = function () {
    return this;
  };
  exports.warn = function (message) {
    return context.call({ prefix: 'w:' }).prefix + message;
  };
}

exports.create = function () {
  return {
    value: 1,
    get() {
      return this.value;
    },
  };
};

((exports.f = function () {
  return 2;
}),
  (exports.obj = {
    get() {
      return this.v;
    },
  }));
