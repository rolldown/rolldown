fn main() {
  use napi_build::setup;
  // wasm32-wasip1 and wasm32-wasip1-threads emit IDENTICAL `rustc --print cfg`
  // sets (same `target_env = "p1"`; `target_feature = "atomics"` is set for
  // NEITHER), so the two can only be told apart via the cargo TARGET.
  println!("cargo::rustc-check-cfg=cfg(rolldown_wasi_threads)");
  if std::env::var("TARGET").as_deref() == Ok("wasm32-wasip1-threads") {
    println!("cargo::rustc-cfg=rolldown_wasi_threads");
  }
  // On wasm32-wasip1-threads, `setup()` also links napi's allocator lock (napi enables
  // napi-build's `wasi-heap-sync`). The global allocator stays `System`, which ends in
  // wasi-libc's `malloc`, so Rust allocations take the same lock.
  // See internal-docs/async-runtime/implementation.md, "Threaded WASI heap sync".
  emit_use_mimalloc_cfg();
  setup();
}

/// Sets `cfg(use_mimalloc)` when mimalloc is the global allocator. `mimalloc-safe` is
/// only a dependency on the targets `Cargo.toml` declares it for, so the target checks
/// here must match those `cfg`s.
fn emit_use_mimalloc_cfg() {
  println!("cargo::rustc-check-cfg=cfg(use_mimalloc)");
  let has_feature = |name: &str| std::env::var_os(format!("CARGO_FEATURE_{name}")).is_some();
  let target_cfg = |name: &str| std::env::var(format!("CARGO_CFG_{name}")).unwrap_or_default();
  let is_wasm = target_cfg("TARGET_FAMILY").split(',').any(|family| family == "wasm");
  let is_ohos = target_cfg("TARGET_ENV") == "ohos";
  if has_feature("MIMALLOC") && !has_feature("DEFAULT_GLOBAL_ALLOCATOR") && !is_wasm && !is_ohos {
    println!("cargo::rustc-cfg=use_mimalloc");
  }
}
