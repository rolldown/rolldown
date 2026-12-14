import defer * as t from './t.js';
import { load } from './x0.js';

globalThis.events = [];
globalThis.read = () => t.value;
export const loaded = load()
  .then((d0) => d0.load())
  .then(() => globalThis.events);
export const read = () => t.value;
