import './a.js';
import './b.js';

globalThis.loadFirst = () => import('./first.js');
globalThis.loadSecond = () => import('./second.js');
