use std::sync::Arc;

use napi::Either;
use napi_derive::napi;
use rolldown_common::{ExportsKind, side_effects::DeterminedSideEffects};

/// Each field is built when JS reads it: most plugins read only one or two fields of an info.
#[napi]
pub struct BindingModuleInfo {
  inner: Arc<rolldown_common::ModuleInfo>,
}

fn ids<'a>(ids: impl IntoIterator<Item = &'a rolldown_common::ModuleId>) -> Vec<&'a str> {
  ids.into_iter().map(rolldown_common::ModuleId::as_str).collect()
}

#[napi]
impl BindingModuleInfo {
  pub fn new(inner: Arc<rolldown_common::ModuleInfo>) -> Self {
    Self { inner }
  }

  #[napi(getter)]
  pub fn id(&self) -> &str {
    self.inner.id.as_str()
  }

  #[napi(getter)]
  pub fn importers(&self) -> Vec<&str> {
    ids(&self.inner.importers)
  }

  #[napi(getter)]
  pub fn dynamic_importers(&self) -> Vec<&str> {
    ids(&self.inner.dynamic_importers)
  }

  #[napi(getter)]
  pub fn imported_ids(&self) -> Vec<&str> {
    ids(&self.inner.imported_ids)
  }

  #[napi(getter)]
  pub fn dynamically_imported_ids(&self) -> Vec<&str> {
    ids(&self.inner.dynamically_imported_ids)
  }

  #[napi(getter)]
  pub fn exports(&self) -> Vec<&str> {
    self.inner.exports.iter().map(oxc::str::CompactStr::as_str).collect()
  }

  #[napi(getter)]
  pub fn is_entry(&self) -> bool {
    self.inner.is_entry
  }

  #[napi(getter, ts_return_type = "'es' | 'cjs' | 'unknown'")]
  pub fn input_format(&self) -> &'static str {
    match self.inner.input_format {
      ExportsKind::Esm => "es",
      ExportsKind::CommonJs => "cjs",
      ExportsKind::None => "unknown",
    }
  }

  #[napi(getter)]
  pub fn code(&self) -> Option<&str> {
    self.inner.code.as_deref()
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
