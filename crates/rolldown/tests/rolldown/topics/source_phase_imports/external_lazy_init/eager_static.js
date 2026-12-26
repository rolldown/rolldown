import source wasm from 'wasm-pkg/add.wasm';
globalThis.__runs.push('eager_static');
export { wasm as staticWasm };
