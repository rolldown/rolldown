var require = require || null;
if (require) {
  exports.dep = require('./dep.cjs').value;
}
