exports.read = function () {
  return this.getConfig().port;
};
exports.getConfig = function () {
  this.version++;
  return this._cfg;
};
exports._cfg = { port: 3000 };
exports.version = 1;
exports.LIMIT = 10;
exports.table = 'unused service';
