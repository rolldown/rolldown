use rolldown_common::{Log, LogLevel, NormalizedBundlerOptions};
use rolldown_error::{BuildDiagnostic, Diagnostic, DiagnosticOptions, EventKindSwitcher};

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
