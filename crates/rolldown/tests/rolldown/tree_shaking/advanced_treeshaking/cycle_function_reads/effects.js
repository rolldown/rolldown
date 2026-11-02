import { legacy_mode_flag } from './flags.js';
import { mode_label } from './runtime.js';

export function schedule() {
  return legacy_mode_flag ? 'DEAD_schedule' : mode_label();
}
