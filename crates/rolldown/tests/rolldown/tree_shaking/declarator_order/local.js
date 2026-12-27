const early = later,
  later = 42;
export { later };

function unused() {
  return import('./never-loaded.js');
}
