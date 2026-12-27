// As in the walk's `ignore`, the wildcards of a negated glob match names that start with `.`, so
// `**/b.js` leaves out `.dot/b.js` without `exhaustive` too. Vite keeps it there.
const modules = import.meta.glob(['./dir/.dot/*.js', './dir/src/*.js', '!**/b.js']);

export { modules };
