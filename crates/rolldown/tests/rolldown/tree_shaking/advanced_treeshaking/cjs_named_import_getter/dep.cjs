Object.defineProperty(exports, 'value', {
  get() {
    globalThis.reads = (globalThis.reads ?? 0) + 1;
    return 0;
  },
});
