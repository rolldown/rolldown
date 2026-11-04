// An arrow function has no own `prototype`, so the write fails on the read-only property that
// code added to `Function.prototype`.
Object.defineProperty(Function.prototype, 'prototype', {
  value: 0,
  writable: false,
  configurable: true,
});
const arrow = () => {};
arrow.prototype = { x: 1 };
arrow.label = 'arrow';
