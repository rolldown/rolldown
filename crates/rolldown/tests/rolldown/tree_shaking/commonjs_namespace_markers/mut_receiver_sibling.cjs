module.exports = require('./mut_receiver_leaf.cjs');
module.exports.reset = function () {
  this.default = { used: 99 };
};
