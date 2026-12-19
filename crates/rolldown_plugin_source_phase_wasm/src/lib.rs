//! Loads the module that holds the source of a bundled `.wasm` file for a source phase import
//! (`import source x from './a.wasm'`).
//!
//! The module loader gives such an import its own module id (see
//! `ModuleId::new_source_phase`). This plugin loads that id: it emits the `.wasm` file as an
//! asset, and generates a module whose default export is the `WebAssembly.Module`. The
//! `experimental.wasmSourcePhase` option selects how the generated module gets it.
//!
//! See internal-docs/source-phase-imports/implementation.md.

use std::borrow::Cow;

use arcstr::ArcStr;
use rolldown_common::{
  InvalidWasmModule, ModuleType, OutputFormat, ResolvedExternal, WasmSourcePhase,
  side_effects::HookSideEffects,
};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookRenderChunkArgs, HookRenderChunkReturn,
  HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn, HookUsage, Plugin, PluginContext,
  PluginHookMeta, PluginOrder, SharedLoadPluginContext,
};
use rolldown_plugin_utils::{emit_asset_bytes, read_asset, rewrite_emitted_asset_references};
use rolldown_utils::{concat_string, url::clean_url};

/// The external id prefix of the emitted `.wasm` asset. `render_chunk` replaces it with the path
/// of the asset, relative to the chunk.
pub const SOURCE_PHASE_WASM_PREFIX: &str = "__ROLLDOWN_SOURCE_PHASE_WASM__#";

/// Generated wrapper source for the `preserve` and `default-import` strategies, which load the
/// emitted `.wasm` asset through an external placeholder specifier.
pub fn external_asset_wrapper_code(
  strategy: WasmSourcePhase,
  reference_id: &str,
) -> Option<String> {
  match strategy {
    // `export { wasm as default }` re-exports the binding, so the importer binds directly to
    // the source import of the asset.
    WasmSourcePhase::Preserve => Some(format!(
      "import source wasm from \"{SOURCE_PHASE_WASM_PREFIX}{reference_id}\";\nexport {{ wasm as default }};\n"
    )),
    // Not a re-export: a re-exported default import of an external gets a name made from the
    // external id, which is the placeholder here.
    WasmSourcePhase::DefaultImport => Some(format!(
      "import wasm from \"{SOURCE_PHASE_WASM_PREFIX}{reference_id}\";\nexport default wasm;\n"
    )),
    WasmSourcePhase::Fetch | WasmSourcePhase::Fs => None,
  }
}

/// The magic number `\0asm` and the version 1, the first 8 bytes of a WebAssembly module.
const WASM_HEADER: &[u8; 8] = b"\0asm\x01\0\0\0";

/// Compile options required by the WebAssembly ESM Integration specification
/// (`parse a WebAssembly module`): enable the `js-string` builtins and the
/// `wasm:js/string-constants` imported string constants namespace. Engines that do not support
/// `WebAssemblyCompileOptions` ignore the extra argument per WebIDL rules.
/// See internal-docs/source-phase-imports/design.md, principle 3.
const WASM_COMPILE_OPTIONS: &str =
  r#"{ builtins: ["js-string"], importedStringConstants: "wasm:js/string-constants" }"#;

/// The specification compiles the file of a source phase import at link time, also when no code
/// reads the source, so an invalid file stops the program. Tree shaking can remove an unused
/// import, so check the header at build time. The rest of the file is not validated.
/// See internal-docs/source-phase-imports/design.md, principle 6.
fn check_wasm_header(bytes: &[u8]) -> Result<(), InvalidWasmModule> {
  if bytes.starts_with(WASM_HEADER) {
    return Ok(());
  }
  Err(InvalidWasmModule(
    "The file is not a WebAssembly module: it does not start with the magic number `\\0asm` and the version 1 (`00 61 73 6d 01 00 00 00`).".to_string(),
  ))
}

#[derive(Debug)]
pub struct SourcePhaseWasmPlugin {
  strategy: WasmSourcePhase,
  format: OutputFormat,
}

impl SourcePhaseWasmPlugin {
  pub fn new(strategy: WasmSourcePhase, format: OutputFormat) -> Self {
    Self { strategy, format }
  }

  /// The `preserve` and `default-import` strategies import the asset as an external module.
  fn imports_asset_as_external(&self) -> bool {
    matches!(self.strategy, WasmSourcePhase::Preserve | WasmSourcePhase::DefaultImport)
  }
}

impl Plugin for SourcePhaseWasmPlugin {
  const META: rolldown_plugin::PluginMeta<'static> = rolldown_plugin::PluginMeta::builtin(
    "Loads bundled WebAssembly files for source phase imports.",
  );

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:source-phase-wasm")
  }

  fn register_hook_usage(&self) -> HookUsage {
    if self.imports_asset_as_external() {
      HookUsage::ResolveId | HookUsage::Load | HookUsage::RenderChunk
    } else {
      HookUsage::Load
    }
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    // The placeholder ids are ours. Other plugins must not resolve them. The result depends only
    // on the specifier.
    Some(PluginHookMeta { order: Some(PluginOrder::Pre), cache: Some(true) })
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if !args.specifier.starts_with(SOURCE_PHASE_WASM_PREFIX) {
      return Ok(None);
    }
    Ok(Some(HookResolveIdOutput {
      id: ArcStr::from(args.specifier),
      external: Some(ResolvedExternal::Bool(true)),
      side_effects: Some(HookSideEffects::False),
      ..Default::default()
    }))
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    // Run after user plugins, so they can load the source in a different way. The persistent cache
    // records the emitted asset and replays it, as for `builtin:asset-module`. The code depends on
    // the strategy, which is in the options hash.
    Some(PluginHookMeta { order: Some(PluginOrder::Post), cache: Some(true) })
  }

  async fn load(&self, ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if !args.source_phase {
      return Ok(None);
    }
    // The raw id has neither the source phase marker nor the import attributes.
    let clean_id = clean_url(args.raw_id);
    if !clean_id.ends_with(".wasm") {
      return Ok(None);
    }

    // Check the strategy here and not in the module loader: a user plugin that loads the source
    // itself runs before this hook and can support any output. The module loader reports this
    // error at the `import source` of the user.
    self.strategy.check_output(self.format)?;

    let bytes = read_asset(clean_id, |e| {
      anyhow::anyhow!("Failed to read WebAssembly module {clean_id}: {e}")
    })
    .await?;
    check_wasm_header(&bytes)?;
    let reference_id = emit_asset_bytes(&ctx, clean_id, bytes).await?;
    ctx.associate_module_with_file_ref(args.id, &reference_id);
    ctx.add_watch_file(clean_id);

    let code = match self.strategy {
      WasmSourcePhase::Preserve | WasmSourcePhase::DefaultImport => {
        external_asset_wrapper_code(self.strategy, &reference_id)
          .expect("preserve and default-import always have external asset wrapper code")
      }
      // Stream when `WebAssembly.compileStreaming` is available and the response has the
      // unparameterized `application/wasm` MIME type (case-insensitive per the WebAssembly Web
      // API). If `compileStreaming` rejects with a `TypeError` before reading or locking the body
      // (for example, Node.js rejecting mixed-case `APPLICATION/WASM`), fall back to
      // `response.arrayBuffer()` and `WebAssembly.compile()`. Check `response.ok` first so non-2xx
      // responses reject with a `TypeError` instead of compiling an error body.
      // See internal-docs/source-phase-imports/design.md, principle 3.
      WasmSourcePhase::Fetch => concat_string!(
        "export default await fetch(import.meta.ROLLDOWN_FILE_URL_",
        reference_id,
        ").then((response) => {\n\
        \tif (!response.ok) throw new TypeError(`WebAssembly response has status code ${response.status}`);\n\
        \tconst compileOptions = ",
        WASM_COMPILE_OPTIONS,
        ";\n\
        \tconst compile = () => response.arrayBuffer().then((bytes) => WebAssembly.compile(bytes, compileOptions));\n\
        \tif (typeof WebAssembly.compileStreaming === \"function\" && response.headers.get(\"content-type\")?.toLowerCase() === \"application/wasm\") {\n\
        \t\treturn WebAssembly.compileStreaming(response, compileOptions).catch((error) => {\n\
        \t\t\tif (error instanceof TypeError && !response.bodyUsed && !response.body?.locked) return compile();\n\
        \t\t\tthrow error;\n\
        \t\t});\n\
        \t}\n\
        \treturn compile();\n\
        });\n"
      ),
      WasmSourcePhase::Fs => format!(
        "import {{ readFileSync }} from \"node:fs\";\nexport default new WebAssembly.Module(readFileSync(new URL(import.meta.ROLLDOWN_FILE_URL_{reference_id})), {WASM_COMPILE_OPTIONS});\n"
      ),
    };

    Ok(Some(HookLoadOutput {
      code: code.into(),
      description: Some(arcstr::literal!(
        "Exports the WebAssembly.Module for a source phase import."
      )),
      module_type: Some(ModuleType::Js),
      // A source phase import does not evaluate the module. When nothing reads the source,
      // tree shaking removes the generated module.
      side_effects: Some(HookSideEffects::False),
      ..Default::default()
    }))
  }

  fn render_chunk_meta(&self) -> Option<PluginHookMeta> {
    // Replace the placeholders before user plugins see the code.
    Some(PluginHookMeta { order: Some(PluginOrder::Pre), cache: None })
  }

  async fn render_chunk(
    &self,
    ctx: &PluginContext,
    args: &HookRenderChunkArgs<'_>,
  ) -> HookRenderChunkReturn {
    Ok(rewrite_emitted_asset_references(ctx, args, SOURCE_PHASE_WASM_PREFIX))
  }
}
