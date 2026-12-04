exports.select = (flag) => (flag ? require('node:path') : require('node:url'));
exports.selectOrDefault = (id) => (id == null ? require('node:fs') : require(id));
