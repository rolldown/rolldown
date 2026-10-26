import * as ns from './mod.cjs';
const read = (object, key) => object[key];
console.log(JSON.stringify(read(ns, 'a')));
