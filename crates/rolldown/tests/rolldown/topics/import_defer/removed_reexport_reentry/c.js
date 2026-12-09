// `t` imports this module through `a.js` and `lib/b.js`, so `t` is not ready while this module evaluates.
import defer * as t from './t.js';

let result;
try {
  result = t.value;
} catch (error) {
  result = error.name;
}
globalThis.events.push('c reads ' + result);
export const c = 'C';
