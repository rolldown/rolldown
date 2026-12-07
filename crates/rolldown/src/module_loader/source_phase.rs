//! Module loader rules for source phase imports.
//!
//! See internal-docs/source-phase-imports/implementation.md.

use rolldown_common::{
  ImportKind, NormalModule, NormalizedBundlerOptions, RawImportRecord, ResolvedId,
};
use rolldown_error::BuildDiagnostic;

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
  let message = format!(
    "\"{}\" cannot be imported in the source phase. Rolldown supports source phase imports of external modules only.{}",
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
