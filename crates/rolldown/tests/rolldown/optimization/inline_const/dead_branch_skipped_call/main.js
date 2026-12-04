import { DEV, VALUE } from './env.js';
import { helper } from './helper.js';

// `DEV` is false, so the value of `Math.abs` does not change the results.
if (DEV && Math.abs(VALUE)) helper();
if (+(DEV && Math.abs(VALUE))) helper();
// A condition inside the arguments of a call keeps its value.
globalThis.argument = String(DEV ? helper() : 'live');
globalThis.live = true;
