// A name that starts with `!` stays a name when the glob is cut to the part below the walk root,
// in a glob and in a negated one.
const modules = import.meta.glob('./pages/!a.js');
const negated = import.meta.glob(['./pages/*.js', '!./pages/!a.js']);

export { modules, negated };
