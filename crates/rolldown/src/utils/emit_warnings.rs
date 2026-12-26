use arcstr::ArcStr;
use rolldown_common::{Log, LogLevel, NormalizedBundlerOptions};
use rolldown_error::{BuildDiagnostic, Diagnostic, DiagnosticOptions, EventKindSwitcher};
use rustc_hash::FxHashMap;

/// Scan-stage warnings already emitted for modules fetched in an earlier scan (such as the HMR
/// stage of an `HmrRebuild` task). Used by a follow-up rebuild to skip those exact duplicates
/// without dropping warnings from newly discovered or re-edited modules.
#[derive(Debug, Default, Clone)]
pub struct EmittedScanWarnings {
  /// Maps each module id that emitted warnings to its scanned source and emitted `EventKind`
  /// discriminants.
  modules: FxHashMap<ArcStr, (ArcStr, Vec<u32>)>,
}

impl EmittedScanWarnings {
  pub fn record(&mut self, module_id: ArcStr, source: ArcStr, warnings: &[BuildDiagnostic]) {
    if warnings.is_empty() {
      return;
    }
    let kinds = warnings.iter().map(|warning| warning.kind() as u32).collect();
    self.modules.insert(module_id, (source, kinds));
  }

  /// Drops warnings that were already emitted for the same `(module_id, source)` and keeps any
  /// new or changed ones.
  pub fn filter_unemitted(
    &mut self,
    module_id: &str,
    source: &str,
    warnings: &mut Vec<BuildDiagnostic>,
  ) {
    if warnings.is_empty() {
      return;
    }
    let Some((emitted_source, emitted_kinds)) = self.modules.get_mut(module_id) else {
      return;
    };
    if emitted_source.as_str() != source {
      return;
    }
    warnings.retain(|warning| {
      let kind = warning.kind() as u32;
      if let Some(pos) = emitted_kinds.iter().position(|emitted| *emitted == kind) {
        emitted_kinds.swap_remove(pos);
        false
      } else {
        true
      }
    });
  }
}

/// Controls how `ModuleLoader::fetch_modules` handles scan-stage warnings.
#[derive(Debug, Default)]
pub enum ScanWarningsMode {
  /// Leave scan-stage warnings in `ModuleLoaderOutput::warnings` for downstream callers.
  #[default]
  Keep,
  /// Emit scan-stage warnings via `on_log` before returning; if `on_log` errors, revert
  /// the partial scan via `revert_partial_scan`. On success, clear them so later stages
  /// do not emit the same warnings again.
  ///
  /// Any warnings matching `already_emitted` (same module id, source, and warning kind) are
  /// skipped so a follow-up rebuild in an `HmrRebuild` task does not emit the same scan
  /// warnings twice while still emitting warnings from newly discovered or modified modules.
  Emit { already_emitted: EmittedScanWarnings },
}

impl ScanWarningsMode {
  pub fn emit() -> Self {
    Self::Emit { already_emitted: EmittedScanWarnings::default() }
  }
}

/// Outcome of scan-stage warning emission during `compute_hmr_update_for_file_changes`.
#[derive(Debug, Default)]
pub enum HmrScanWarningsOutcome {
  /// The HMR stage did not emit scan warnings (e.g. `Noop` or the scan failed before warning
  /// emission).
  #[default]
  NotEmitted,
  /// The HMR stage scanned modules and emitted their scan-stage warnings cleanly.
  Emitted(EmittedScanWarnings),
  /// `on_log` threw while emitting scan-stage warnings; the partial scan was already reverted
  /// and queued in `pending_rescans`. Carries the error message for a follow-up rebuild.
  Failed(String),
  /// The scan failed before its warnings could be emitted. The task emits them when no rebuild
  /// follows; otherwise the rebuild emits them after scanning again.
  FailedScan(Vec<BuildDiagnostic>),
}

/// Emit build warnings via the `on_log` callback.
///
/// Respects `log_level: Silent` and `options.checks`, batch-renders diagnostics so the per-source
/// line index is built once rather than per warning (#9748), and dispatches sequentially so a
/// handler that throws to abort the build stops at the first failure without invoking later
/// handlers.
pub async fn emit_warnings(
  warnings: &[BuildDiagnostic],
  options: &NormalizedBundlerOptions,
) -> anyhow::Result<()> {
  if warnings.is_empty() || options.log_level == Some(LogLevel::Silent) {
    return Ok(());
  }
  let Some(on_log) = options.on_log.as_ref() else {
    return Ok(());
  };

  let warnings: Vec<&BuildDiagnostic> = warnings
    .iter()
    .filter(|d| {
      options.warn_checks.contains(EventKindSwitcher::from_bits_truncate(1 << d.kind() as u32))
    })
    .collect();
  if warnings.is_empty() {
    return Ok(());
  }

  let diagnostic_options = DiagnosticOptions { cwd: options.cwd.clone() };
  let diagnostics: Vec<Diagnostic> =
    warnings.iter().map(|warning| warning.to_diagnostic_with(&diagnostic_options)).collect();
  let rendered = Diagnostic::render_batch(&diagnostics, rolldown_error::stderr_supports_color());

  for (warning, rendered) in warnings.into_iter().zip(rendered) {
    on_log.call(LogLevel::Warn, Log::from_rendered(warning, rendered)).await?;
  }
  Ok(())
}
