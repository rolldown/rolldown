export const load = () => import(/* @vite-ignore */ './runtime.js' as string);
export const folded = () => import(/* @vite-ignore */ true ? './a.js' : './b.js');
export const asset = new URL(/* @vite-ignore */ './runtime.bin' as string, import.meta.url);
