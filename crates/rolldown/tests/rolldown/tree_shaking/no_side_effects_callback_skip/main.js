import './pure-cjs-branch.js';
import { wrap, sepWrap, makeKey, identity, dropCallback } from './pure.js';

const Comp = wrap(() => {
  console.log('arrow');
});
const SepComp = sepWrap(() => {
  console.log('sep');
});
const NestedSep = sepWrap({
  cb: () => {
    wrap(() => lateBinding);
  },
});
try {
  wrap({
    cb() {
      wrap(() => lateBinding);
    },
  });
} finally {
  sepWrap(0);
}
try {
  dropCallback(() => {
    sepWrap();
  });
} finally {
  wrap({
    cb: () => lateBinding,
  });
}
identity({
  load() {
    sepWrap();
    return [lateBinding, import('./lazy.js')];
  },
});
(() => api[makeKey()]())();
(function () {
  api[makeKey()]();
})();
let lateBinding = globalThis.late;
console.log(lateBinding);
