'use strict';
exports.a = function () {
  return 1;
};
exports.b = () => exports.a();
