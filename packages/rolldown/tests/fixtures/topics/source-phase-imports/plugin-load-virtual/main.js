import source foo from 'foo.wasm';

const { exports } = await WebAssembly.instantiate(foo);
console.log(exports.add(1, 2));
