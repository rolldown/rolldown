import './early.js';
import { Heavy } from './heavy.js';
import { a } from './cycle-a.js';

globalThis.__issue11692Order.push(Heavy(), a);
