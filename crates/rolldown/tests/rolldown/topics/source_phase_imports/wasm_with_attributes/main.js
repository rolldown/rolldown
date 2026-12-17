import source wasm from './add.wasm';
import source wasmWithAttributes from './add.wasm' with { type: 'x' };

export { wasm, wasmWithAttributes };
