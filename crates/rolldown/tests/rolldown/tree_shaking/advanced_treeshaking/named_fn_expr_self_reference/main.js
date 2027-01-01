const fact = function f(n) {
  return n <= 2 ? n : n * f(n - 1);
};
export const factResult = fact(5);

export const log = [];
(function cb(a, b) {
  log.push(b || 'first');
  if (!b) cb(1, 'second');
})(1);

export const later = new Promise((resolve) => {
  (function cb(a, b) {
    if (b) resolve(b);
    else setTimeout(cb, 0, 1, 'later');
  })(1);
});
