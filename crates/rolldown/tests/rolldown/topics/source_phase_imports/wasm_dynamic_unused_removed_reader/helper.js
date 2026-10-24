export const value = 'ready';
// Tree shaking removes this export. Its call reads the source, but it must not keep the call in
// `main.js`.
export const unused = () => import.source('./bad.wasm');
