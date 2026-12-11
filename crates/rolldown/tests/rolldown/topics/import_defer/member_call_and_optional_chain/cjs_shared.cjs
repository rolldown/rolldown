require('./log.cjs').push('shared');

exports.nil = null;
exports.str = 'shared';
exports.obj = {
  method() {
    return this === exports.obj;
  },
};
