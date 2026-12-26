// The keys are sorted by the whole path, as in vite's dev server, so `user-admin/` comes before
// `user/`: `-` sorts before `/`.
const modules = import.meta.glob('./modules/**/*.js');

export { modules };
