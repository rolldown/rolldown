// `d1.js` enters this module before `t.js` evaluates, so the read throws.
try {
  globalThis.events.push(globalThis.read());
} catch (error) {
  globalThis.events.push(error.name);
}
