// `c` is not used, so tree shaking removes `lib/b.js`.
import { c } from './lib/b.js';

globalThis.events.push('a');
