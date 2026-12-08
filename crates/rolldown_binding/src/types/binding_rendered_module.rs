use napi::{Env, bindgen_prelude::Unknown};
use napi_derive::napi;
use rolldown_common::{Modules, RenderedModule};

use super::build_scope::to_unknown;

/// The modules of a chunk as plain data, for an output that a wasm build returns.
#[napi(object, object_from_js = false)]
pub struct BindingModulesData {
  pub keys: Vec<String>,
  pub values: Vec<BindingRenderedModuleData>,
}

#[napi(object, object_from_js = false)]
pub struct BindingRenderedModuleData {
  pub code: Option<String>,
  pub rendered_length: u32,
  pub rendered_exports: Vec<String>,
}

impl From<&Modules> for BindingModulesData {
  fn from(modules: &Modules) -> Self {
    Self {
      keys: modules.keys.iter().map(ToString::to_string).collect(),
      values: modules
        .values
        .iter()
        .map(|module| BindingRenderedModuleData {
          code: module.code(),
          rendered_length: rendered_length(module),
          rendered_exports: module.rendered_exports.iter().map(ToString::to_string).collect(),
        })
        .collect(),
    }
  }
}

/// `code.length` without materializing `code`.
fn rendered_length(module: &RenderedModule) -> u32 {
  u32::try_from(module.rendered_utf16_length()).unwrap_or(u32::MAX)
}

fn module(modules: &Modules, index: u32) -> napi::Result<&RenderedModule> {
  modules
    .values
    .get(index as usize)
    .map(AsRef::as_ref)
    .ok_or_else(|| napi::Error::from_reason(format!("No module at index {index} of the chunk")))
}

/// The keys of `chunk.modules`. JS reads each module by its index in them.
pub fn module_keys<'env>(env: &'env Env, modules: &Modules) -> napi::Result<Unknown<'env>> {
  to_unknown(env, modules.keys.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
}

pub fn module_code(modules: &Modules, index: u32) -> napi::Result<Option<String>> {
  Ok(module(modules, index)?.code())
}

pub fn module_rendered_length(modules: &Modules, index: u32) -> napi::Result<u32> {
  Ok(rendered_length(module(modules, index)?))
}

pub fn module_rendered_exports<'env>(
  env: &'env Env,
  modules: &Modules,
  index: u32,
) -> napi::Result<Unknown<'env>> {
  let module = module(modules, index)?;
  to_unknown(env, module.rendered_exports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
}
