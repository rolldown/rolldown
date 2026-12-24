Object.defineProperty(require('./mut_before_leaf.cjs'), 'default', {
  get() {
    return { used: 42 };
  },
  set() {
    globalThis.__mutBeforeSetterRan = (globalThis.__mutBeforeSetterRan || 0) + 1;
  },
  configurable: true,
});
