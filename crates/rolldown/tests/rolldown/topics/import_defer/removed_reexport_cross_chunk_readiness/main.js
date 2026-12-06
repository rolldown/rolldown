import './events.js';
import defer * as t from './t.js';
import { d } from './lib/d.js';

globalThis.events.push('main ' + d + ' ' + t.value);
