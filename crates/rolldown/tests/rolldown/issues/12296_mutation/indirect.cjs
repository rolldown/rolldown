exports.indirect = () => 42;
const alias = exports;
alias.indirect = function () {
  return this;
};
