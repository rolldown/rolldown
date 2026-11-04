// An arrow function, an async function, and a method have no own `prototype`, so a write to it
// runs the setter that code added to `Function.prototype`. With two writes, the DCE of the scan
// stage keeps each binding.
Object.defineProperty(Function.prototype, 'prototype', {
  set(value) {
    globalThis.log.push(value.name);
  },
  configurable: true,
});
const arrow = () => {};
arrow.prototype = { name: 'LIVE_arrow_setter' };
arrow.label = 'arrow';
async function asyncFn() {}
asyncFn.prototype = { name: 'LIVE_async_setter' };
const holder = {
  method() {},
};
holder.method.prototype = { name: 'LIVE_method_setter' };
holder.label = 'holder';
class Holder {
  static method() {}
}
Holder.method.prototype = { name: 'LIVE_static_method_setter' };
delete Function.prototype.prototype;
