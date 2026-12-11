import external from './external.cjs';

export const staticTag = external.tag;
export const loadSource = () => import.source('./add.wasm');
