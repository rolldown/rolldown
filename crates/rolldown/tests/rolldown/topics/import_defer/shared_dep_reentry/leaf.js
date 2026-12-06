// `t1` starts this module. `t2` also imports it, so `t2` is not ready while it evaluates.
try {
  globalThis.events.push(globalThis.readOther());
} catch (error) {
  globalThis.events.push(error.name);
}
export const leaf = 1;
