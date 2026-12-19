exports.api = null;
exports.loaded = false;
Object.defineProperty(exports, 'api', {
  get() {
    exports.loaded = true;
    return 42;
  },
});
