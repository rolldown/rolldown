import { dropCallback, DEBUG } from './pure.js';

console.log('cjs-branch');
if (DEBUG) {
  exports.unused = /* @__PURE__ */ dropCallback(() => require('./cjs-dep.js'));
}
