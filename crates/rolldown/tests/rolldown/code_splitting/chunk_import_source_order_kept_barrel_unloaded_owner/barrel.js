import { mutate } from './state.js';

export { snapshot } from './pure.js';
mutate();
globalThis.barrelRan = true;
