var __assign = (this && this.__assign) || function () {};
exports.a = 'basic-ref-with-named-default-a';
exports.b = 'basic-ref-with-named-default-unused';
exports.getConfig = function () {
  return this._cfg;
};
exports._cfg = { port: 3000 };
exports.unused = function () {
  return this.b;
};
