import './no-side-effects.js';

function run() {
  globalThis.calls.push('after no side effects');
}
run();
