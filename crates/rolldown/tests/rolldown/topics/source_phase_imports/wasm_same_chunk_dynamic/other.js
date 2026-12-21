// Dead call: must not force `main.js` to keep or export `add_exports`.
import.source('./add.wasm');

export const loadShared = () => import.source('./b.wasm');
