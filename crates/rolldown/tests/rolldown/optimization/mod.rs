// Only Rust-based tests are declared here.
// Other subdirectories (inline_const, inline_empty_function_call, pife_for_module_wrappers)
// use fixture-based tests with _config.json and _test.mjs, run by the Node.js test harness.
mod chunk_merging;
mod lazy_barrel;
mod runtime_star;
