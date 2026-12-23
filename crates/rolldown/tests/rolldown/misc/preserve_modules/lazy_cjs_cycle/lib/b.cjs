exports.a = () => require('./a.cjs');
exports.dir = __dirname;
exports.file = __filename;
exports.read = (name) => require('./' + name);
