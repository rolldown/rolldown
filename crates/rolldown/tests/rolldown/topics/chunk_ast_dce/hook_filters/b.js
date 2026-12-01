import { shared, INLINED } from './shared.js';
import dep from './cjs-dep.cjs';
console.log(shared(), INLINED, dep, '\x5f_ESCAPED_MARK');
