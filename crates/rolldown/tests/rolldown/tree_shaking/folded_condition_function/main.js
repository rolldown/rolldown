import { declared, listed } from './noop.js';
import './object.js';

declared('unused');
listed('unused');

(await import('./named.js')).fn();
(await import('./default.js')).default();
