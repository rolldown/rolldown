//! Module loader rules for source phase imports.
//!
//! See internal-docs/source-phase-imports/implementation.md.

use rolldown_common::{
  ImportKind, NormalModule, NormalizedBundlerOptions, RawImportRecord, ResolvedId,
};
use rolldown_error::BuildDiagnostic;
use rolldown_utils::url::clean_url;

/// Whether a source phase import of the raw id `raw_id` gets a derived source module. Only
/// `.wasm` files have a source that Rolldown can bundle.
pub fn has_bundled_source(raw_id: &str) -> bool {
  clean_url(raw_id).ends_with(".wasm")
}

/// Returns a diagnostic when a source phase import cannot be bundled.
///
/// An external keeps the phase in the output. Only the `esm` format can hold a static
/// `import source` declaration, so other formats are an error. `import.source()` is an expression,
/// so it stays valid in every format.
///
/// Per the spec, a JavaScript module has no source: `GetModuleSource()` throws a `SyntaxError`.
/// - A static `import source` of it fails at link time, so the whole module graph can never run.
///   Rolldown reports that at build time as an error.
/// - A dynamic `import.source()` of it rejects only when it runs. Rolldown keeps that behavior
///   (the finalizer renders a rejected promise) and only warns.
pub fn check_source_phase_importee(
  importer: &NormalModule,
  rec: &RawImportRecord,
  resolved_id: &ResolvedId,
  options: &NormalizedBundlerOptions,
) -> Option<BuildDiagnostic> {
  let is_static = rec.kind == ImportKind::Import;
  if resolved_id.external.is_external() {
    if is_static && !options.format.keep_esm_import_export_syntax() {
      return Some(BuildDiagnostic::source_phase_format_unsupported(
        importer.id.as_arc_str().clone(),
        importer.ecma_view.source.clone(),
        rec.state.span,
        format!(
          "The source phase import of the external module \"{}\" needs the `esm` output format. The `{}` format cannot express `import source`.",
          rec.module_request,
          options.format.as_str()
        ),
      ));
    }
    return None;
  }
  // A bundled `.wasm` file: the module task gave it the derived id, and the source phase wasm
  // plugin loads it. Check the raw id too: a specifier such as `./a.js?rolldown-source` gives an
  // id with the marker, but `./a.js` is still a JavaScript module.
  if resolved_id.id.is_source_phase() && has_bundled_source(resolved_id.id.raw_id()) {
    return None;
  }
  let message = format!(
    "\"{}\" has no source representation, so it cannot be imported in the source phase. Rolldown supports source phase imports of WebAssembly (`.wasm`) files and of external modules.{}",
    rec.module_request,
    if is_static {
      ""
    } else {
      " This `import.source()` call rejects with a `SyntaxError` at runtime."
    }
  );
  let diagnostic = BuildDiagnostic::non_external_source_phase_import(
    importer.id.as_arc_str().clone(),
    importer.ecma_view.source.clone(),
    rec.state.span,
    message,
  );
  Some(if is_static { diagnostic } else { diagnostic.with_severity_warning() })
}
