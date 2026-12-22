globalThis.__freezeEvents.push('dep');
Object.freeze = (value) => {
  globalThis.__freezeEvents.push('shim');
  return value;
};
export default 42;
