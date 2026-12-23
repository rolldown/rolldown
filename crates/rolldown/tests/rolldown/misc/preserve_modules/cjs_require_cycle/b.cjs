const a = require('./a.cjs');
exports.name = 'b';
exports.partial = a.name;
exports.a = a;
