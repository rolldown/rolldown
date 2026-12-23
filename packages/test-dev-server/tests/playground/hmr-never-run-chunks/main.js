import './other.js';

const show = (name, value) => {
  document.querySelector(`.${name}`).textContent = value;
};

// Each `import()` loads a chunk that no code loaded yet.
window.loadEsm = () => import('./dep.js').then((m) => show('esm', m.value));
window.loadCjs = () => import('./dep-cjs.cjs').then((m) => show('cjs', m.value));
window.loadPage = () => import('./page.js').then((m) => show('page', m.value));
window.loadCounted = () => import('./counted.js');
window.loadRoute2 = () => import('./route2.js');
