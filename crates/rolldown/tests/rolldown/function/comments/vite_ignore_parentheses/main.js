export const load = () => import(/* @vite-ignore */ ('./runtime.js'));
export const choose = (flag) => import(/* @vite-ignore */ (flag ? './a.js' : './b.js'));
export const trailing = () => import(('pkg') /* @vite-ignore */);
