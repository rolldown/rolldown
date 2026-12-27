await Promise.all([import('./z.js'), import('./a.js')]);

export const log = globalThis.log;
