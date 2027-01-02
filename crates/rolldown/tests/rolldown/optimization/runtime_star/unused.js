// Nothing reads `sep`, so the barrel needs no runtime lookup.
import { leaf } from './unused-reexport.js';
import { sep } from './static-barrel.js';
console.log(leaf);
