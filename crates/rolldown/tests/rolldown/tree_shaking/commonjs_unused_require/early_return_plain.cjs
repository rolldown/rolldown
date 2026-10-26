if (typeof window === 'undefined') {
  return;
}
(globalThis.log ||= []).push('early_return_plain');
