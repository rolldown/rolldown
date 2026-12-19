export function load() {
  const lib = require('./a.js');
  return [lib.early, lib.before, lib.read(), lib.held(), lib.methods.read(), lib.messages()];
}
