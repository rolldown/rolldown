fn main() {
  use napi_build::setup;
  println!("cargo::rustc-check-cfg=cfg(tokio_unstable)");
  emit_use_mimalloc_cfg();
  emit_emscripten_link_args();
  setup();
}

fn emit_emscripten_link_args() {
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("emscripten") {
    // By default Emscripten grows its memory to at least 1.2 times its size, which adds tens of MiB
    // to a big heap. Grow it by at least 1 MiB instead: a smaller step grows more often, and V8
    // changes the page permissions of the whole memory on every grow.
    println!("cargo::rustc-link-arg=-sMEMORY_GROWTH_LINEAR_STEP=1048576");
    // emcc runs Binaryen's optimizer from -O2 up (rustc passes -Os). LLVM already optimized the
    // code (fat LTO), and Binaryen's bigger functions cost V8 more time and memory to compile, so
    // link at -O1, without wasm-opt, as the WASI builds are.
    println!("cargo::rustc-link-arg=-O1");
  }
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
