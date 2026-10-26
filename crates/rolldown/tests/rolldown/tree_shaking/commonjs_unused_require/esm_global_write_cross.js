import { pure } from './pure.js';
// The cross-module pass finds that `pure()` has no side effects. The write still stays.
exports.esmWriteCross = pure();
export {};
