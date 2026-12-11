import { addModule } from './a.js';
import { addSource, checkShadow } from './b.js';
import { getLocalShared } from './c.js';
import source entryWasmB from 'wasm-pkg/add.wasm';
import source entryWasmA from 'wasm-pkg/add.wasm';

export { addModule, addSource, checkShadow, getLocalShared };
export const getEntryWasms = () => [entryWasmB, entryWasmA];
