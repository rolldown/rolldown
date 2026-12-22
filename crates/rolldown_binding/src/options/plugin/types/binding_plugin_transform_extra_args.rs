use super::binding_import_attributes::BindingImportAttributes;

// This struct is used to both pass to JS and receive from JS:
// - Pass to JS: Created in js_plugin.rs and passed to JS plugin transform hooks
// - Receive from JS: Received in binding_callable_builtin_plugin.rs when calling builtin plugins from JS
#[napi_derive::napi(object)]
#[derive(Default, Debug)]
pub struct BindingTransformHookExtraArgs {
  pub module_type: String,
  /// The id without the source phase marker and import attributes. Omitted when equal to the id.
  pub raw_id: Option<String>,
  #[napi(ts_type = "Record<string, string>")]
  pub attributes: Option<BindingImportAttributes>,
  /// Omitted when `false`.
  pub source_phase: Option<bool>,
}
