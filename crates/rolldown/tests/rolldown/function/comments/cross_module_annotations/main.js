import './after-pure.js';
import './after-no-side-effects.js';
import './eval.js';

function run() {
  globalThis.calls.push('after eval');
}
run();
