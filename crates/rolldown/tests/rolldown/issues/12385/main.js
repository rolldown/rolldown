import { defaults } from './generate.js';
export { check, repeated, written } from './generate.js';

// The write becomes observable when the other module keeps the fallback branch.
export function update() {
  defaults.enabled = true;
}

// Reassigning a binding can change the value at an already recorded call site.
let options = {};
const present = (value) => (value ? 1 : 0);
const read = () => present(options) + present({});
export const before = read();
options = null;
export const after = read();
