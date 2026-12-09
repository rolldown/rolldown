globalThis.events.push('b start');
const m = await import('./a.js');
globalThis.events.push(`b got:${m.d}`);
export const b = 'b';
