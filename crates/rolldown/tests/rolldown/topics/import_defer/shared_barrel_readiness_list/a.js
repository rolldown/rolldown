export const a = globalThis.calls.push('a');
try {
  globalThis.calls.push(globalThis.readSecond());
} catch (error) {
  globalThis.calls.push(error.name);
}
