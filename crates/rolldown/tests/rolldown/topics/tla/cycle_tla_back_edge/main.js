import './pause.js';
import { message } from './b.js';

globalThis.__cycleTlaBackEdge = { message, lazy: import('./b.js') };
