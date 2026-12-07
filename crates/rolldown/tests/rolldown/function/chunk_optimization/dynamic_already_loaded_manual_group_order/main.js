import './a.js';
import './shared.js';
globalThis.__lazy = () => import('./lazy.js');
