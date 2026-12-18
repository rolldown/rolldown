// `t` imports this module through `a.js` and `d.js`, so `t` is not ready while this module evaluates.
import { l } from './l.js';

export const s = 's ' + l + ' reads ' + globalThis.readT();
