import { enable_legacy_mode_flag, legacy_mode_flag } from './flags.js';
import { schedule } from './effects.js';

export function mode_label() {
  if (legacy_mode_flag) {
    enable_legacy_mode_flag();
    return 'DEAD_legacy';
  }
  return 'runes';
}
// A closure that a statement creates exists only after `flags.js` ran.
function make(fn) {
  return () => fn();
}
export const enabled_handler = make(() => (legacy_mode_flag ? 'DEAD_handler' : 'handler'));
export function register() {
  return schedule();
}
