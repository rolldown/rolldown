function init() {
  exports.b = 2;
}
exports.a = globalThis.START ?? 1;
if (globalThis.NEVER) exports.c = 3;
init();
