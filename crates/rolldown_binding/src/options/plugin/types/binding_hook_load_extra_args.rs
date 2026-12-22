use super::binding_import_attributes::BindingImportAttributes;

#[napi_derive::napi(object, object_from_js = false)]
#[derive(Default, Debug)]
/// The extra arguments of `load`. Rolldown sends them only for a module with import attributes or
/// a source phase module.
pub struct BindingHookLoadExtraArgs {
  /// The id without the source phase marker and import attributes.
  pub raw_id: String,
  #[napi(ts_type = "Record<string, string>")]
  pub attributes: BindingImportAttributes,
  pub source_phase: bool,
}
