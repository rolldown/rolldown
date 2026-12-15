// `x`: two CommonJS modules. `y`: two CommonJS modules behind an ES module barrel.
// `z`: two CommonJS modules that each re-export another one. Only `w` is not ambiguous.
export * from './a.cjs';
export * from './b.cjs';
export * from './barrel.js';
export * from './index1.cjs';
export * from './index2.cjs';
