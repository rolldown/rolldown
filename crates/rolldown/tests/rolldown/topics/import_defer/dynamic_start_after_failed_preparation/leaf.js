// `t` is not evaluated, and its walk passes `d0.js` to this module, which is evaluating.
try {
  globalThis.events.push(globalThis.readT());
} catch (error) {
  globalThis.events.push(error.name);
}
