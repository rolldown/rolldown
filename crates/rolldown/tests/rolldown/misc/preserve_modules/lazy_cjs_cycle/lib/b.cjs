exports.a = () => require('./a.cjs');
exports.dir = __dirname;
exports.read = (name) => require('./' + name);
