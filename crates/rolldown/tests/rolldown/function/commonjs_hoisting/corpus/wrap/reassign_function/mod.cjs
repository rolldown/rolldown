'use strict';
module.exports = function greet(n) {
  return 'hi ' + n;
};
module.exports.loud = (n) => 'HI ' + n.toUpperCase();
