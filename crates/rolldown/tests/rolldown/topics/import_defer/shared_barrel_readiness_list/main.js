import './setup.js';
import defer * as unused from './lib/unused.js';
import './lib/unused.js';
import defer * as first from './first.js';
import defer * as second from './second.js';
import defer * as third from './third.js';
import defer * as fourth from './fourth.js';
import './a.js';
import './b.js';
import './c.js';
import './d.js';

export const read = () => [first.value, second.value, third.value, fourth.value];
