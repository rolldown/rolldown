const z = await import('./z.js');
const y = await z.later();
const a = await y.later();
export const value = z.value;
export const wrapped = a.wrap();
