require('./log.cjs').push('cjs');

exports.obj = {
  method(arg) {
    return [this === exports.obj, arg];
  },
  'kebab-method'(arg) {
    return [this === exports.obj, arg];
  },
  nested: {
    tag(s, v) {
      return [this === exports.obj.nested, s[0], v];
    },
  },
};
exports.maybe = Math.random() < 0 ? {} : null;
exports.nil = null;
exports.undef = undefined;
exports.str = 'world';
exports.num = 7;
