const evaluated = require('./evaluated.js');
// A direct `eval` can read any binding in scope.
exports.read = () => eval('evaluated.unread');
