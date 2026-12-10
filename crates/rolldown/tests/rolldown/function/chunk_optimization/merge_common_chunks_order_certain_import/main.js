import './setup.js';
import './late.js';

globalThis.loadRoute = () => import('./route.js');
