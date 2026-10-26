module.exports = require('./forwarded.js');
const other = require('./other.js');
globalThis.otherKeep = other.keep;
