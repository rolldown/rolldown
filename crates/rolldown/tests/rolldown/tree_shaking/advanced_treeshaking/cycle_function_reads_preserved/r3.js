// `m3.js` runs before `o3.js`, which is outside the cycle, and calls `f3`.
import './m3.js';
import { x3 } from './o3.js';

export function f3() {
  return x3 === 'set' ? 'NEVER_set' : 'LIVE_cycle_before_owner';
}
