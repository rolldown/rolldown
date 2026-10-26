globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import { listed } from './lib.js';

listed();
const [first] = listed();

export const done = true;
