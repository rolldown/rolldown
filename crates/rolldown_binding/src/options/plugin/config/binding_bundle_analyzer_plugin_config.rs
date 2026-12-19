#[expect(deprecated)]
use rolldown_plugin_bundle_analyzer::BundleAnalyzerPlugin;

/// @deprecated Use `devtools: { mode: 'report' }` for build reports.
#[napi_derive::napi(object)]
#[derive(Debug, Default)]
pub struct BindingBundleAnalyzerPluginConfig {
  /// Output filename for the bundle analysis data (default: "analyze-data.json")
  ///
  /// @deprecated Devtools report mode manages its own output filenames.
  pub file_name: Option<String>,
  /// Output format: "json" (default) or "md" for LLM-friendly markdown
  ///
  /// @deprecated Devtools report mode writes both JSON and Markdown.
  #[napi(ts_type = "'json' | 'md'")]
  pub format: Option<String>,
}

#[expect(deprecated)]
impl From<BindingBundleAnalyzerPluginConfig> for BundleAnalyzerPlugin {
  fn from(value: BindingBundleAnalyzerPluginConfig) -> Self {
    Self { file_name: value.file_name, format: value.format }
  }
}
