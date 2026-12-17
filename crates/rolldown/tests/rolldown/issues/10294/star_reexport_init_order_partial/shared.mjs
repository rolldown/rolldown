export * from './lib/wrapper.mjs';
import { other } from './lib/index.mjs';
globalThis.setup = other();
export const local = () => 0;
