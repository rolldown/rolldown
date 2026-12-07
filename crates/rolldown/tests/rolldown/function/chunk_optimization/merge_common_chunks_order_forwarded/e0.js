import './consumer.js';
import './b0.js';

globalThis.load = () => [import('./consumer.js'), import('./forward.js'), import('./b0.js')];
