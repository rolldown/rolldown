// A glob that ends in `/` names a folder, so it imports nothing, as in vite.
const modules = import.meta.glob(['./dir/', './dir/a.js']);

export { modules };
