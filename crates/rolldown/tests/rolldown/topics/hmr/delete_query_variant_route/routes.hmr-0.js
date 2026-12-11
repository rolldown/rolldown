import { route } from './about.js';

export const routes = [route];
globalThis.__routes = routes.map((route) => route.name);

import.meta.hot.accept();
