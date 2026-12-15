import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
// Each entry is on the `export *` chain of the other, so neither copies the names of
// `cjs.cjs`. The build must not panic, and both chunks must load.
require('./dist/main.js');
require('./dist/other.js');
