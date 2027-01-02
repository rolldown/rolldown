const show = (name, value) => {
  document.querySelector(`.${name}`).textContent = value;
};

// The entry chunk wraps each module below, and none of them runs until the test calls one of
// these functions.
window.runCjs = () => show('cjs', require('./cjs/dep.cjs').value);
window.runCjsDep = () => show('cjs-dep', require('./cjs-dep/mid.cjs').get());
window.runEsm = () => show('esm', require('./esm/dep.js').value);
window.runEsmDep = () => show('esm-dep', require('./esm-dep/mid.js').get());
