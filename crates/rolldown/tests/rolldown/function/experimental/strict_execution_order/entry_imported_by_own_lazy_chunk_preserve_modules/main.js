export default function shared() {
  return 'shared';
}
globalThis.__loaded = import('./lazy.js').then((m) => m.run());
