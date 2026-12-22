// `middle.js` has dynamic exports, but nothing reads the namespace object of this module. So
// `export *` of it does not keep `enable_chained`.
export let chained = false;

export function enable_chained() {
  chained = true;
}

export * from './middle.js';
