import { wrap, sepWrap, makeKey } from './pure.js';

const Comp = wrap(() => {
  console.log('arrow');
});
const FnComp = wrap(function () {
  console.log('fn');
});
const SepComp = sepWrap(() => {
  console.log('sep');
});
const NestedSep = sepWrap({
  cb: () => {
    wrap(() => lateBinding);
  },
});
(() => api[makeKey()]())();
let lateBinding = 'kept';
console.log(lateBinding);
