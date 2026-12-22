// As in vite, negated globs are read below the directory the other globs share, so
// `./dir/*/b.js`, which starts above it, leaves nothing out.
const modules1 = import.meta.glob(['./dir/pages/*.js', '!./dir/*/b.js']);
// As in vite, `node_modules` is left out only below that directory, so this one is kept.
const modules2 = import.meta.glob('./node_modules/dep/*.js');

export { modules1, modules2 };
