import { run } from './cycle.js';

export const prefix = globalThis.prefix ?? 'a';
export const eager = () => run();

export async function load() {
  return (await import('./cycle.js')).run();
}
