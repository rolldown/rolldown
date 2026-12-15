let flag = false;
Object.defineProperties(exports, {
  a: { get: () => flag },
  b: { get: () => (flag = true) },
});
