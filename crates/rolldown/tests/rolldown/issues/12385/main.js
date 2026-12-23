import { defaults } from './generate.js';
export { check, written } from './generate.js';

// The write becomes observable when the other module keeps the fallback branch.
export function update() {
  defaults.enabled = true;
}
