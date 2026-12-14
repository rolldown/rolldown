// Declared after `before_error.js` and before `main.js` in the same chunk to
// cover both TDZ (`ReferenceError`) before initialization and shadowing capture
// after initialization.
export const TypeError = class TypeError extends Error {};
