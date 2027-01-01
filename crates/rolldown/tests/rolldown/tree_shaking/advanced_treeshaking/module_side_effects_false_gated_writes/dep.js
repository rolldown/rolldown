export let direct = false;
direct = true;
export { indirect } from './dep2.js';
export const options = { enabled: false };
function enable() {
  options.enabled = true;
}
enable();
