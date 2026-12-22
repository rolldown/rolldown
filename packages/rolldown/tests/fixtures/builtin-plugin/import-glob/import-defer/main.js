export { log } from './log.js';

export const lazy = import.meta.glob('./pages/*.js', { phase: 'defer' });
export const eager = import.meta.glob('./pages/*.js', { eager: true, phase: 'defer' });
