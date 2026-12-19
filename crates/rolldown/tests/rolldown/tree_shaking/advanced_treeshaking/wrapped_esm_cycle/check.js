const lib = require('./a.js');
export const before = [lib.held(), lib.methods.read()];
