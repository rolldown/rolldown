import source wasm from './add.wasm';

globalThis.result = new WebAssembly.Instance(wasm).exports.add(1, 2);
