import { v as v5 } from './m5.js';
import { v as v6 } from './vendor/m6.js';
globalThis.__loads['m3->m5'] = () => import('./m5.js');
globalThis.__loads['m3->m4'] = () => import('./m4.js');
export const v = 'm3(' + [v5, v6].join(',') + ')';
