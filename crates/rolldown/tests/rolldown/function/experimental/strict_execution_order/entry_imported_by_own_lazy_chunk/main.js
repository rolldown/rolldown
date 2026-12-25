export function shared() {
  return 'shared';
}
globalThis.__events = [...(globalThis.__events ?? []), 'main'];
export const loaded = import('./lazy.js').then((m) => m.run());
