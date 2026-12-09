// `a` starts this module. `b` reaches it through `mid`, so `b` is not ready while it evaluates.
try {
  globalThis.events.push(globalThis.readOther());
} catch (error) {
  globalThis.events.push(error.name);
}
export const leaf = 1;
