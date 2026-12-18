import 'setup';
import './shared.js';
import * as self from './a.js';
globalThis.order.push(`a ${typeof self}`);
