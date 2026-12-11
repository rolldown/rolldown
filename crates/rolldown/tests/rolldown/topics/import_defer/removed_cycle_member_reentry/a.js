// `d` is not used, so tree shaking removes `lib/d.js`.
import d from './lib/d.js';

globalThis.events.push('a');
