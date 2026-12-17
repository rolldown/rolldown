import source add from './add.wasm';

const { exports } = new WebAssembly.Instance(add);
console.log(exports.add(1, 2));
