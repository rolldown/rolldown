import source wasm from './add.wasm';
console.log(wasm);
// An expression is valid in every format, so this one is kept as written.
import.source('./add.wasm').then(console.log);
