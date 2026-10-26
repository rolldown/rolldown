import m from './mod.cjs';
function mutate(object) {
  object.a = 10;
}
mutate(m);
console.log(JSON.stringify([Object.keys(m), m.a]));
