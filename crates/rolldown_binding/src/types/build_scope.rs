//! Build data that JS reads. See
//! internal-docs/bundler-data-lifecycle/implementation.md ("Build data that hooks get").

use std::sync::{Arc, Weak};

use napi::{Env, bindgen_prelude::ToNapiValue, bindgen_prelude::Unknown};
use rolldown_common::BuildScope;
use rolldown_plugin::PluginContextMeta;

/// The error of every JS object that can no longer reach its build.
pub const BUILD_FINISHED_ERROR: &str =
  "This plugin context or build data can no longer be used because its build has finished";

pub fn build_finished() -> napi::Error {
  napi::Error::new(napi::Status::Closing, BUILD_FINISHED_ERROR)
}

/// What `weak` points to, while its build or a final output that JS keeps owns it.
pub fn upgrade<T>(weak: &Weak<T>) -> napi::Result<Arc<T>> {
  weak.upgrade().ok_or_else(build_finished)
}

/// The scope of the build of these plugin contexts, while the build runs.
pub fn build_scope(meta: &PluginContextMeta) -> napi::Result<Arc<BuildScope>> {
  meta.scope().ok_or_else(build_finished)
}

/// `data` for a JS object of the build: the build keeps it until it finishes.
pub fn retained<T: Send + Sync + 'static>(scope: &BuildScope, data: &Arc<T>) -> Weak<T> {
  scope.retain(data);
  Arc::downgrade(data)
}

/// Converts a value that borrows from build data while the data is alive.
pub fn to_unknown<V: ToNapiValue>(env: &Env, value: V) -> napi::Result<Unknown<'_>> {
  let raw = unsafe { V::to_napi_value(env.raw(), value)? };
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw) })
}

/// The data of an output object: owned by an output that the build returned, or reached through
/// a `Weak` from an output that a hook gets (see [`retained`]).
pub enum DataRef<T> {
  Owned(Arc<T>),
  Weak(Weak<T>),
}

impl<T> DataRef<T> {
  pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> napi::Result<R> {
    match self {
      Self::Owned(data) => Ok(f(data)),
      Self::Weak(data) => Ok(f(&*upgrade(data)?)),
    }
  }

  /// The address of the data, which no other data has while this data is alive.
  pub fn identity(&self) -> usize {
    match self {
      Self::Owned(data) => Arc::as_ptr(data).addr(),
      Self::Weak(data) => data.as_ptr().addr(),
    }
  }

  /// Gives up the ownership of the data: a later read fails unless something else keeps it.
  pub fn release(&mut self) -> Option<Arc<T>> {
    let Self::Owned(data) = self else { return None };
    let data = Arc::clone(data);
    *self = Self::Weak(Arc::downgrade(&data));
    Some(data)
  }
}
