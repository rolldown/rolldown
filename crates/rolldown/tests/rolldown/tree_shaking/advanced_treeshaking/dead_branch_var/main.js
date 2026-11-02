// The dead branch declares a `var`. The branch goes, so its call of `set_hydrating` does not
// make `hydrating` unknown, and the other reads of the flag fold too.
let hydrating = false;
function set_hydrating(value) {
  hydrating = value;
}
export function if_block() {
  if (hydrating) {
    var DEAD_anchor = globalThis.DEAD_anchor_node;
    set_hydrating(false);
    console.log('DEAD_branch', DEAD_anchor);
  }
  return 'if_block';
}
export function component() {
  if (hydrating) console.log('DEAD_component');
  return 'component';
}

// A statement after a `return` that always runs declares a `var`. It goes, so its call of
// `set_mode` does not make `mode` unknown.
let mode = 'client';
function set_mode(value) {
  mode = value;
}
function ready() {
  return true;
}
export function early() {
  if (ready()) return 'early';
  var DEAD_late = set_mode('DEAD_server');
  console.log(DEAD_late);
  return DEAD_late;
}
export function render() {
  if (mode !== 'client') console.log('DEAD_render');
  return 'render';
}
