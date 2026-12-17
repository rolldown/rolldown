use std::sync::{Arc, Weak};

use napi::{Either, Env, bindgen_prelude::Unknown};
use napi_derive::napi;
use rolldown_common::{ExportsKind, side_effects::DeterminedSideEffects};

use crate::{
  options::plugin::types::binding_shared_string::BindingSharedString,
  types::build_scope::{to_unknown, upgrade},
};

/// A module info of the dev engine's module graph. Its fields are copied when it is made; `code`
/// is read from the engine while the engine keeps this version of the module, so a kept info does
/// not keep the code until the GC collects it.
#[napi]
pub struct BindingModuleInfo {
  inner: Weak<rolldown_common::ModuleInfo>,
  #[napi(ts_type = "string")]
  pub id: BindingSharedString,
  #[napi(ts_type = "Array<string>")]
  pub importers: Vec<BindingSharedString>,
  #[napi(ts_type = "Array<string>")]
  pub dynamic_importers: Vec<BindingSharedString>,
  #[napi(ts_type = "Array<string>")]
  pub imported_ids: Vec<BindingSharedString>,
  #[napi(ts_type = "Array<string>")]
  pub dynamically_imported_ids: Vec<BindingSharedString>,
  pub exports: Vec<String>,
  pub is_entry: bool,
  #[napi(ts_type = "'es' | 'cjs' | 'unknown'")]
  pub input_format: String,
}

#[napi]
impl BindingModuleInfo {
  pub fn new(inner: Arc<rolldown_common::ModuleInfo>) -> Self {
    let input_format = input_format(inner.input_format);
    Self {
      id: BindingSharedString::from(inner.id.as_arc_str().clone()),
      importers: inner
        .importers
        .iter()
        .map(|id| BindingSharedString::from(id.as_arc_str().clone()))
        .collect(),
      dynamic_importers: inner
        .dynamic_importers
        .iter()
        .map(|id| BindingSharedString::from(id.as_arc_str().clone()))
        .collect(),
      imported_ids: inner
        .imported_ids
        .iter()
        .map(|id| BindingSharedString::from(id.as_arc_str().clone()))
        .collect(),
      dynamically_imported_ids: inner
        .dynamically_imported_ids
        .iter()
        .map(|id| BindingSharedString::from(id.as_arc_str().clone()))
        .collect(),
      is_entry: inner.is_entry,
      exports: inner.exports.iter().map(ToString::to_string).collect(),
      input_format: input_format.to_string(),
      inner: Arc::downgrade(&inner),
    }
  }

  #[napi(getter, ts_return_type = "string | null")]
  pub fn code<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    to_unknown(env, upgrade(&self.inner)?.code.as_deref())
  }
}

/// A field of `ModuleInfo` that JS reads through `getModuleInfoField` of a plugin context or a
/// chunking context.
#[napi]
pub enum BindingModuleInfoField {
  Code,
  Importers,
  DynamicImporters,
  ImportedIds,
  DynamicallyImportedIds,
  Exports,
  IsEntry,
  InputFormat,
}

/// `field` of `info` as a JS value, or `undefined` without `info`.
pub fn module_info_field<'env>(
  env: &'env Env,
  info: Option<&rolldown_common::ModuleInfo>,
  field: BindingModuleInfoField,
) -> napi::Result<Unknown<'env>> {
  let Some(info) = info else { return to_unknown(env, ()) };
  let ids = |ids: &rolldown_common::ModuleIdList| {
    to_unknown(env, ids.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
  };
  match field {
    BindingModuleInfoField::Code => to_unknown(env, info.code.as_deref()),
    BindingModuleInfoField::Importers => ids(&info.importers),
    BindingModuleInfoField::DynamicImporters => ids(&info.dynamic_importers),
    BindingModuleInfoField::ImportedIds => ids(&info.imported_ids),
    BindingModuleInfoField::DynamicallyImportedIds => ids(&info.dynamically_imported_ids),
    BindingModuleInfoField::Exports => {
      to_unknown(env, info.exports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
    }
    BindingModuleInfoField::IsEntry => to_unknown(env, info.is_entry),
    BindingModuleInfoField::InputFormat => to_unknown(env, input_format(info.input_format)),
  }
}

fn input_format(kind: ExportsKind) -> &'static str {
  match kind {
    ExportsKind::Esm => "es",
    ExportsKind::CommonJs => "cjs",
    ExportsKind::None => "unknown",
  }
}

pub fn to_binding_module_side_effects(
  side_effects: DeterminedSideEffects,
) -> Either<bool, &'static str> {
  match side_effects {
    DeterminedSideEffects::UserDefined(value) | DeterminedSideEffects::Analyzed(value) => {
      Either::A(value)
    }
    DeterminedSideEffects::NoTreeshake => Either::B("no-treeshake"),
  }
}

/// The JS `treeshake.moduleSideEffects` function, which the getter and setter of
/// `ModuleInfo.moduleSideEffects` pass when the option is a function.
pub type BindingModuleSideEffectsOptionFn<'a> =
  napi::bindgen_prelude::Function<'a, napi::bindgen_prelude::FnArgs<(String, bool)>, Option<bool>>;

/// Calls `call_option`, or gives no result when the option is not a function.
pub fn call_module_side_effects_option(
  call_option: Option<&BindingModuleSideEffectsOptionFn<'_>>,
  raw_id: &str,
  external: bool,
) -> anyhow::Result<Option<bool>> {
  match call_option {
    Some(call_option) => Ok(call_option.call((raw_id.to_string(), external).into())?),
    None => Ok(None),
  }
}
