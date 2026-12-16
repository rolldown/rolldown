const { x } = require('./read_only.cjs');
module.exports = [x, require('./read_only.cjs').x];
