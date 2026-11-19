fn main() {
  use napi_build::setup;
  println!("cargo::rustc-check-cfg=cfg(tokio_unstable)");
  emit_use_mimalloc_cfg();
  setup();
}

/// Sets `cfg(use_mimalloc)` when mimalloc is the global allocator. `mimalloc-safe` and
/// `libmimalloc-sys2` are only dependencies on the targets `Cargo.toml` declares them for,
/// so the target checks here must match those `cfg`s.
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
