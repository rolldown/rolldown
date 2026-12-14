// `require()` of an ES module makes this chunk use `__toCommonJS`.
globalThis.log.push(require('./dep.js').dep);
