use std::fmt::Display;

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
  /// `await WebAssembly.compileStreaming(fetch(url))`. Uses top-level await, so it needs the
  /// `esm` format.
  Fetch,
  /// `new WebAssembly.Module(readFileSync(url))` with `node:fs`. Needs `import.meta.url`, so it
  /// needs the `esm` format, or the `cjs` format with the `node` platform.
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

  /// Checks that the code of this strategy can work in `format` on `platform`.
  /// - `preserve` and `default-import` import the asset with an `import` declaration, and `fetch`
  ///   uses top-level await. These need the `esm` format.
  /// - `fs` reads the file at `import.meta.ROLLDOWN_FILE_URL_<ref>`, which needs
  ///   `import.meta.url`. Outside the `esm` format, only `cjs` for Node.js can polyfill it.
  pub fn check_output(
    self,
    format: OutputFormat,
    platform: Platform,
  ) -> Result<(), UnsupportedWasmSourcePhase> {
    if format.keep_esm_import_export_syntax() {
      return Ok(());
    }
    let message = match self {
      Self::Fs if format.can_polyfill_import_meta_url(platform) => return Ok(()),
      Self::Fs => format!(
        "The `fs` strategy of `experimental.wasmSourcePhase` needs the `esm` output format, or the `cjs` format with `platform: 'node'`. The format is `{}` and the platform is `{platform}`.",
        format.as_str()
      ),
      _ => format!(
        "The `{}` strategy of `experimental.wasmSourcePhase` needs the `esm` output format, but the format is `{}`.{}",
        self.as_str(),
        format.as_str(),
        if matches!(format, OutputFormat::Cjs) {
          " For Node.js, you can also set `experimental.wasmSourcePhase` to `fs` and `platform` to `node`."
        } else {
          ""
        }
      ),
    };
    Err(UnsupportedWasmSourcePhase(message))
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

impl TryFrom<&str> for WasmSourcePhase {
  type Error = String;

  fn try_from(value: &str) -> Result<Self, Self::Error> {
    match value {
      "preserve" => Ok(Self::Preserve),
      "default-import" => Ok(Self::DefaultImport),
      "fetch" => Ok(Self::Fetch),
      "fs" => Ok(Self::Fs),
      _ => Err(format!("Unknown wasm source phase strategy: {value}")),
    }
  }
}
