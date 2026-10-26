if (typeof window === 'undefined') {
  return require('./empty.cjs');
}
(globalThis.log ||= []).push('early_return');
