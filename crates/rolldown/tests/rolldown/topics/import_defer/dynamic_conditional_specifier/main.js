import { log } from './log.js';

const ns = await import.defer(globalThis.usePForDeferTest ? './p.js' : './q.js');
log.push('after import');
export const value = ns.value;
export { log };
