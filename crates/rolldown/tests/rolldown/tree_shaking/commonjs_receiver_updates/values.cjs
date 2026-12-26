exports.isWin = process.platform === 'win32';
exports.platform = process.platform === 'win32' ? 'win' : 'other';
exports.KEY = Symbol('key');
if (typeof process === 'object') exports.h = h;
function h() {
  return 7;
}
exports.LIMIT = 10;
exports.extra = 'unused values';
