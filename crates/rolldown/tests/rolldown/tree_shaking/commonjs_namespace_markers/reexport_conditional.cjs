if (typeof process === 'object') {
  module.exports = require('./cond_target.cjs');
} else {
  module.exports = require('./fallback.cjs');
}
