import './first.js';
import './middle.js';
import './last.js';

globalThis.loads = { left: () => import('./left.js'), right: () => import('./right.js') };
