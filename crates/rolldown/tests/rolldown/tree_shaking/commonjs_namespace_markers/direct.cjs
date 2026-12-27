Object.defineProperty(exports, '__esModule', { value: true });
function parse() {
  return this.answer();
}
function answer() {
  return 42;
}
// The default object needs the functions, but the named assignments can drop.
exports.parse = parse;
exports.answer = answer;
exports.unused = 'UNUSED';
exports.default = { parse, answer };
exports.DEBUG = false;
