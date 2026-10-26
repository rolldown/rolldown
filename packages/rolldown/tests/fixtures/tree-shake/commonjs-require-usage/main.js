// Smoke test that the object form of `treeshake.commonjs` reaches the pipeline through the
// binding. The behavior lives in the Rust fixtures in
// `crates/rolldown/tests/rolldown/tree_shaking/commonjs_require_usage`.
const lib = require('./lib.js');

export const value = lib.used;
