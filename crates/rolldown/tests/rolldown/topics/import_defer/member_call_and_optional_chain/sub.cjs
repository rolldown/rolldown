'use strict';

exports.obj = {
  method(arg) {
    return [this === exports.obj, arg];
  },
};
exports.maybe = Math.random() < 0 ? {} : null;
exports.read = function () {
  return this === exports;
};
exports.tag = function (s, v) {
  return [this === exports, s[0], v];
};
