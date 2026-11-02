// A module outside the cycle of `runtime.js` and `effects.js`, which both import it.
export let legacy_mode_flag = false;
export function enable_legacy_mode_flag() {
  legacy_mode_flag = true;
}
