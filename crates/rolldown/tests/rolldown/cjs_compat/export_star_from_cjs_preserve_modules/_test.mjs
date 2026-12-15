import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
// `cjs.cjs` is in its own chunk, so `__reExport` must not call its `module.exports`.
require('./dist/main.js');
require('./dist/barrel.js');
