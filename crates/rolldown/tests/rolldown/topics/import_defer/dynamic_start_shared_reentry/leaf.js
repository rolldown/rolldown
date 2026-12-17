// `t2` also imports this module, so `t2` is not ready while it evaluates.
try {
  globalThis.events.push(globalThis.readOther());
} catch (error) {
  globalThis.events.push(error.name);
}
export const leaf = 1;
