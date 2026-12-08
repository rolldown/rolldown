export const version = 1;
export const load = () => import('./lazy.js');

document.querySelector('.version').textContent = `v${version}`;
// Each run, the first one and each hot update, exposes its own `load`.
window.__load = load;

import.meta.hot?.accept();
