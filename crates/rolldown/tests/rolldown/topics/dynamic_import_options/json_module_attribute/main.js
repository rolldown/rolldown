// A comment on an option must not opt the import out of bundling.
export const loaded = import('./data.json', { with: { type: /* @vite-ignore */ 'json' } }).then(
  (mod) => mod.default.value,
);
