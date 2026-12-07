import { open, log } from './gate.js';

export const keep = () => [import('./holder.js'), import('./other.js')];

const pTrig = import('./trigger.js');
await new Promise((r) => setTimeout(r, 10));
const pRunner = import('./runner.js');
await new Promise((r) => setTimeout(r, 10));
open();
const [r] = await Promise.all([pRunner, pTrig]);
await new Promise((r) => setTimeout(r, 10));
export const result = { rest: r.readRest(), log };
