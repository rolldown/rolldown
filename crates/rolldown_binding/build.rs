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
  emit_threadless_initial_memory();
  setup();
}

/// `wasm32-wasip1` imports a memory that the loader creates with `napi.wasm.threadlessInitialMemory`
/// pages. Without `--initial-memory`, the linker's minimum is only data plus stack, and wasi-libc's
/// `malloc` never uses the pages between that and the loader's size: it grows past them. Matching the
/// two lets `malloc` use them. See internal-docs/async-runtime/implementation.md, "Threadless memory".
fn emit_threadless_initial_memory() {
  if std::env::var("TARGET").as_deref() != Ok("wasm32-wasip1") {
    return;
  }
  let manifest_dir =
    std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo");
  let package_json =
    std::path::Path::new(&manifest_dir).join("../../packages/rolldown/package.json");
  println!("cargo::rerun-if-changed={}", package_json.display());
  let text = std::fs::read_to_string(&package_json).expect("read packages/rolldown/package.json");
  let rest = text
    .split("\"threadlessInitialMemory\":")
    .nth(1)
    .expect("napi.wasm.threadlessInitialMemory in packages/rolldown/package.json")
    .trim_start();
  let digits_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
  let pages: u64 = rest[..digits_end]
    .parse()
    .ok()
    .filter(|pages| *pages > 0)
    .filter(|_| rest[digits_end..].starts_with([',', '}', ' ', '\n', '\r']))
    .expect("napi.wasm.threadlessInitialMemory must be a positive integer number of pages");
  println!("cargo::rustc-link-arg=--initial-memory={}", pages * 64 * 1024);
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
