use std::sync::{Arc, Weak};

use napi::{Env, bindgen_prelude::Unknown};
use rolldown_common::{Modules, RollupRenderedChunk};

use super::{
  binding_rendered_module::{
    module_code, module_keys, module_rendered_exports, module_rendered_length,
  },
  build_scope::{to_unknown, upgrade},
};

/// A rendered chunk that a hook gets. It reads the chunk until the build finishes, and the
/// modules also after that while the output chunk that shares them is alive.
#[napi_derive::napi]
pub struct BindingRenderedChunk {
  chunk: Weak<RollupRenderedChunk>,
  modules: Weak<Modules>,
}

impl BindingRenderedChunk {
  /// The build must keep `chunk` until it finishes. See `retained`.
  pub fn new(chunk: &Arc<RollupRenderedChunk>) -> Self {
    Self { chunk: Arc::downgrade(chunk), modules: Arc::downgrade(&chunk.modules) }
  }
}

#[napi_derive::napi]
impl BindingRenderedChunk {
  #[napi(getter)]
  pub fn get_name(&self) -> napi::Result<String> {
    Ok(upgrade(&self.chunk)?.name.to_string())
  }

  #[napi(getter)]
  pub fn get_is_entry(&self) -> napi::Result<bool> {
    Ok(upgrade(&self.chunk)?.is_entry)
  }

  #[napi(getter)]
  pub fn get_is_dynamic_entry(&self) -> napi::Result<bool> {
    Ok(upgrade(&self.chunk)?.is_dynamic_entry)
  }

  #[napi(getter)]
  pub fn get_facade_module_id(&self) -> napi::Result<Option<String>> {
    Ok(upgrade(&self.chunk)?.facade_module_id.as_deref().map(ToString::to_string))
  }

  #[napi(getter, ts_return_type = "Array<string>")]
  pub fn get_module_ids<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    let chunk = upgrade(&self.chunk)?;
    to_unknown(env, chunk.module_ids.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
  }

  #[napi(getter, ts_return_type = "Array<string>")]
  pub fn get_exports<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    let chunk = upgrade(&self.chunk)?;
    to_unknown(env, chunk.exports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
  }

  #[napi(getter)]
  pub fn get_file_name(&self) -> napi::Result<String> {
    Ok(upgrade(&self.chunk)?.filename.to_string())
  }

  #[napi(getter, ts_return_type = "Array<string>")]
  pub fn get_imports<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    let chunk = upgrade(&self.chunk)?;
    to_unknown(env, chunk.imports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
  }

  #[napi(getter, ts_return_type = "Array<string>")]
  pub fn get_dynamic_imports<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    let chunk = upgrade(&self.chunk)?;
    to_unknown(env, chunk.dynamic_imports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
  }

  /// The keys of `modules`. JS reads each module by its index in them.
  #[napi(ts_return_type = "Array<string>")]
  pub fn get_module_keys<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    module_keys(env, &*upgrade(&self.modules)?)
  }

  #[napi]
  pub fn get_module_code(&self, index: u32) -> napi::Result<Option<String>> {
    module_code(&*upgrade(&self.modules)?, index)
  }

  #[napi]
  pub fn get_module_rendered_length(&self, index: u32) -> napi::Result<u32> {
    module_rendered_length(&*upgrade(&self.modules)?, index)
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_module_rendered_exports<'env>(
    &self,
    env: &'env Env,
    index: u32,
  ) -> napi::Result<Unknown<'env>> {
    module_rendered_exports(env, &*upgrade(&self.modules)?, index)
  }
}
