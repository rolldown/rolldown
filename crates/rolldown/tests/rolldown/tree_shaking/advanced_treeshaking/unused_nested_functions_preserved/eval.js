export function viaEval() {
  function helper() {
    return 'LIVE_eval';
  }
  return eval('helper()');
}
