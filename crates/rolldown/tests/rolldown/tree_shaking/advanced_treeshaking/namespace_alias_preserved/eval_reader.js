import * as evalNs from './eval_target.js';
const evalAlias = evalNs;
export function evalRead() {
  return eval('evalAlias.LIVE_eval');
}
