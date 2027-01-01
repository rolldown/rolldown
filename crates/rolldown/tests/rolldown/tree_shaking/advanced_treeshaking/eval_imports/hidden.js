import { unused } from './unused.js';

// Export it so the initial, per-file DCE cannot remove the eval.
export function dead() {
  eval('unused()');
}

export function hidden() {
  return 'LIVE_eval_only_import';
}
