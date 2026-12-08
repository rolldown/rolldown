export const load = () => import('./dep.js?split');

import.meta.hot.accept();
