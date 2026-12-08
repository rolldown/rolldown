// The preparation of `t` starts `r.js`, and `boom.js` throws. `t.js` and `d0.js` stay unevaluated.
import defer * as t from './t.js';

export const read = () => t.value;
