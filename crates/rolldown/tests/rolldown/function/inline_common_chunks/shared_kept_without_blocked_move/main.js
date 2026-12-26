import './table.js';
import './c.js';
import './shared.js';
globalThis.events.push('main');
globalThis.loads.push(import('./a.js').then((ns) => ns.a()));
