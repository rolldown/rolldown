use std::{fmt::Display, str::FromStr};

#[cfg(feature = "deserialize_bundler_options")]
use schemars::JsonSchema;
#[cfg(feature = "deserialize_bundler_options")]
use serde::Deserialize;

use super::{output_format::OutputFormat, platform::Platform};

/// How the output gets the `WebAssembly.Module` of a bundled `.wasm` file that the input imports
/// in the source phase (`import source x from './a.wasm'`).
/// See internal-docs/source-phase-imports/design.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(rename_all = "kebab-case", deny_unknown_fields)
)]
pub enum WasmSourcePhase {
  /// `import source x from './assets/a-[hash].wasm'`. The runtime must support source phase
  /// imports of WebAssembly, as recent Node.js versions and Cloudflare Workers do. Needs the `esm`
  /// format.
  Preserve,
  /// `import x from './assets/a-[hash].wasm'`. For runtimes and tools that support only a default
  /// import of a `.wasm` file, which gives its `WebAssembly.Module`.
  DefaultImport,
  /// Fetches the asset and compiles it with `WebAssembly.compileStreaming` when supported and the
  /// response has the `application/wasm` MIME type, falling back to `response.arrayBuffer()` and
  /// `WebAssembly.compile`. Passes `{ builtins: ["js-string"], importedStringConstants:
  /// "wasm:js/string-constants" }` as compile options. Uses top-level await, so it needs the `esm`
  /// format.
  Fetch,
  /// `new WebAssembly.Module(readFileSync(url), compileOptions)` with `node:fs` and
  /// `{ builtins: ["js-string"], importedStringConstants: "wasm:js/string-constants" }`. Works in
  /// every format. The default file URL needs `import.meta.url`, so in a format without it, a
  /// `resolveFileUrl` hook must give the URL.
  Fs,
}

impl WasmSourcePhase {
  pub fn default_for_platform(platform: Platform) -> Self {
    match platform {
      Platform::Browser => Self::Fetch,
      Platform::Node => Self::Fs,
      Platform::Neutral => Self::Preserve,
    }
  }

  pub fn as_str(self) -> &'static str {
    match self {
      Self::Preserve => "preserve",
      Self::DefaultImport => "default-import",
      Self::Fetch => "fetch",
      Self::Fs => "fs",
    }
  }

  /// Checks that the code of this strategy can work in `format`.
  /// - `preserve` and `default-import` import the asset with an `import` declaration, and `fetch`
  ///   uses top-level await. These need the `esm` format.
  /// - `fs` passes in every format. It reads the file at `import.meta.ROLLDOWN_FILE_URL_<ref>`, and
  ///   a `resolveFileUrl` hook can give that URL in a format without `import.meta.url`. Without
  ///   such a hook, Rolldown warns with `EMPTY_IMPORT_META`, as for other file URLs.
  pub fn check_output(self, format: OutputFormat) -> Result<(), UnsupportedWasmSourcePhase> {
    if format.keep_esm_import_export_syntax() || matches!(self, Self::Fs) {
      return Ok(());
    }
    Err(UnsupportedWasmSourcePhase(format!(
      "The `{}` strategy of `experimental.wasmSourcePhase` needs the `esm` output format, but the format is `{}`.{}",
      self.as_str(),
      format.as_str(),
      if matches!(format, OutputFormat::Cjs) {
        " For Node.js, you can also set `experimental.wasmSourcePhase` to `fs` and `platform` to `node`."
      } else {
        ""
      }
    )))
  }
}

/// The error of the builtin source phase loader when the strategy cannot work in the output. The
/// module loader reports it as `SOURCE_PHASE_FORMAT_UNSUPPORTED` at the import.
/// See internal-docs/source-phase-imports/implementation.md.
#[derive(Debug)]
pub struct UnsupportedWasmSourcePhase(pub String);

impl Display for UnsupportedWasmSourcePhase {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for UnsupportedWasmSourcePhase {}

/// The error of the builtin source phase loader when a bundled `.wasm` file does not start with the
/// header of a WebAssembly module. The module loader reports it as `UNLOADABLE_DEPENDENCY` at the
/// import, with this message.
/// See internal-docs/source-phase-imports/implementation.md.
#[derive(Debug)]
pub struct InvalidWasmModule(pub String);

impl Display for InvalidWasmModule {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for InvalidWasmModule {}

impl FromStr for WasmSourcePhase {
  type Err = String;

  fn from_str(value: &str) -> Result<Self, Self::Err> {
    match value {
      "preserve" => Ok(Self::Preserve),
      "default-import" => Ok(Self::DefaultImport),
      "fetch" => Ok(Self::Fetch),
      "fs" => Ok(Self::Fs),
      _ => Err(format!("Unknown wasm source phase strategy: {value}")),
    }
  }
}
