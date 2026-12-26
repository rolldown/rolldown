function jsxProd(type) {
  return type;
}
exports.jsx = jsxProd;
exports.jsxs = jsxProd;
exports.useState = function (initial) {
  return [initial];
};
exports.receiver = function () {
  'use strict';
  return () => this;
};
