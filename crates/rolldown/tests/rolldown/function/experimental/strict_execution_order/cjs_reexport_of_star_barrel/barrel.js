// The import puts the `export *` record at index 1, past the only record of `main.cjs`.
import { value } from './leaf.js';
export * from './leaf.js';
