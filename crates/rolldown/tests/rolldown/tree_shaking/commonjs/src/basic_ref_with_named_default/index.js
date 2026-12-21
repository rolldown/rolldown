var __assign =
  (this && this.__assign) ||
  function () {
    __assign = Object.assign;
    return __assign.apply(this, arguments);
  };
var __generator =
  (this && this.__generator) ||
  function () {
    return {
      [Symbol.iterator]: function () {
        return this;
      },
    };
  };
exports.a = 'basic-ref-with-named-default-a';
exports.b = 'basic-ref-with-named-default-unused';
exports.getConfig = function () {
  return __assign({}, this._cfg);
};
exports._cfg = { port: 3000 };
exports.unused = function () {
  return __generator(this.b);
};
