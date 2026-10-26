import m from './mod.cjs';
const key = 'a';
m[key] = 2;
console.log(JSON.stringify(m.a));
