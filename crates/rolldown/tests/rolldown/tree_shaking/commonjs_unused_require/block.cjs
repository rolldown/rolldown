if (typeof window === 'undefined') {
  exports.a = 1;
  (globalThis.log ||= []).push('block');
}
