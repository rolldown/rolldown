export const live = 'LIVE';
export const dead = 'DEAD';

export function load() {
  return import('./main.js').then((ns) => ns.live);
}
