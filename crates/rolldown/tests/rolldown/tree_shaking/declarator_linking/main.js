import { read } from './lib.js';

if (read() !== 1) throw new Error('wrong branch');
