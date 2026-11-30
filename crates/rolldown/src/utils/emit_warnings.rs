use rolldown_common::{Log, LogLevel, NormalizedBundlerOptions};
use rolldown_error::{BuildDiagnostic, Diagnostic, DiagnosticOptions, EventKindSwitcher};

/// Controls how `ModuleLoader::fetch_modules` handles scan-stage warnings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ScanWarningsMode {
  /// Leave scan-stage warnings in `ModuleLoaderOutput::warnings` for downstream callers.
  #[default]
  Keep,
  /// Emit scan-stage warnings via `on_log` before returning; if `on_log` errors, revert
  /// the partial scan via `revert_partial_scan`. On success, clear them so later stages
  /// do not emit the same warnings again.
  Emit,
  /// Discard scan-stage warnings without invoking `on_log` (used by `BundlingTask::rebuild`
  /// when the HMR stage of the same `HmrRebuild` task already emitted them).
  Discard,
}

/// Outcome of scan-stage warning emission during `compute_hmr_update_for_file_changes`.
#[derive(Debug, Default)]
pub enum HmrScanWarningsOutcome {
  /// The HMR stage did not emit scan warnings covering the task's changed files (e.g. `Noop`,
  /// a `hotUpdate` hook replaced the affected set, or the scan failed before warning emission).
  #[default]
  NotEmitted,
  /// The HMR stage scanned the changed files and emitted their scan-stage warnings cleanly.
  Emitted,
  /// `on_log` threw while emitting scan-stage warnings; the partial scan was already reverted
  /// and queued in `pending_rescans`. Carries the error message for a follow-up rebuild.
  Failed(String),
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
      options.checks.contains(EventKindSwitcher::from_bits_truncate(1 << d.kind() as u32))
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
