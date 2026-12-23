globalThis.__markerOnlyForwarderRan = true;
module.exports = require('./marker_only_leaf.cjs');
globalThis.__markerOnlyReadUsed = module.exports.used;
