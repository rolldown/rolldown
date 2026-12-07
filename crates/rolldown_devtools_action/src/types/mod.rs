#[derive(ts_rs::TS, serde::Serialize)]
#[ts(export)]
pub struct InputItem {
  /// For `input: { main: './main.js' }`, `./main.js` has the name `main`.
  /// For `input: ['./main.js']`, `./main.js` doesn't have a name.
  pub name: Option<String>,
  /// For `input: { main: './main.js' }`, `./main.js` is the filename.
  pub filename: String,
}

#[derive(ts_rs::TS, serde::Serialize)]
#[ts(export)]
pub struct PluginItem {
  pub name: String,
  pub plugin_id: u32,
  /// Whether the plugin's hooks run in JavaScript.
  pub is_js: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  #[ts(optional)]
  pub package_name: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  #[ts(optional)]
  pub version: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  #[ts(optional)]
  pub description: Option<String>,
}
