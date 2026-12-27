// Rolldown emits a getter for an external re-export.
Object.defineProperties(exports, {
  __esModule: { value: true },
  [Symbol.toStringTag]: { value: 'Module' },
});
Object.defineProperty(exports, 'a', {
  enumerable: true,
  get() {
    return 1;
  },
});
exports.default = { get: () => 'default' };
exports.get = () => 'named';
