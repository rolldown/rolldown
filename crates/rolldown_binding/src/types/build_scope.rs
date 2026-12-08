//! Build data that JS reads during a build. See
//! internal-docs/bundler-data-lifecycle/implementation.md ("Build data that hooks get").

use std::{
  any::Any,
  sync::{Arc, Mutex, Weak},
};

use arcstr::ArcStr;
use napi::{Env, bindgen_prelude::ToNapiValue, bindgen_prelude::Unknown};
use rolldown_plugin::{PluginContext, PluginContextMeta};
use rustc_hash::FxHashMap;

pub const BUILD_FINISHED_ERROR: &str =
  "This data can no longer be read because its build has finished";

/// Keeps the data that the build gave to JS until the build finishes. The plugin context meta
/// owns it, so it drops with the build's plugin driver.
#[derive(Default)]
pub struct BuildScope {
  retained: Mutex<FxHashMap<usize, Arc<dyn Any + Send + Sync>>>,
  module_keys: Mutex<ModuleKeys>,
}

impl BuildScope {
  pub fn of(ctx: &PluginContext) -> Arc<Self> {
    Self::of_meta(ctx.meta())
  }

  pub fn of_meta(meta: &PluginContextMeta) -> Arc<Self> {
    meta.get_or_insert_with(Arc::default)
  }

  /// A number for `id`, so JS reads module info without giving the id back as a string. A string
  /// that a JS engine got from Wasm and gives back costs more than a number on wasm.
  pub fn module_key(&self, id: &ArcStr) -> u32 {
    self.module_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner).key(id)
  }

  pub fn module_id(&self, key: u32) -> Option<ArcStr> {
    self
      .module_keys
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .ids
      .get(key as usize)
      .cloned()
  }
}

/// Module ids by number. See [`BuildScope::module_key`].
#[derive(Default)]
pub struct ModuleKeys {
  ids: Vec<ArcStr>,
  keys: FxHashMap<ArcStr, u32>,
}

impl ModuleKeys {
  pub fn key(&mut self, id: &ArcStr) -> u32 {
    *self.keys.entry(id.clone()).or_insert_with(|| {
      self.ids.push(id.clone());
      u32::try_from(self.ids.len() - 1).expect("fewer than 2^32 modules")
    })
  }

  pub fn id(&self, key: u32) -> Option<&ArcStr> {
    self.ids.get(key as usize)
  }
}

/// Build data for a JS object. It reads the data while the build runs, and fails with
/// [`BUILD_FINISHED_ERROR`] after that, so a JS object that the GC has not collected yet does not
/// keep the data.
pub struct BuildRef<T> {
  scope: Weak<BuildScope>,
  data: Weak<T>,
}

impl<T> Clone for BuildRef<T> {
  fn clone(&self) -> Self {
    Self { scope: Weak::clone(&self.scope), data: Weak::clone(&self.data) }
  }
}

impl<T: Send + Sync + 'static> BuildRef<T> {
  pub fn new(scope: &Arc<BuildScope>, data: Arc<T>) -> Self {
    let weak = Arc::downgrade(&data);
    let key = Arc::as_ptr(&data).addr();
    scope
      .retained
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .entry(key)
      .or_insert(data as Arc<dyn Any + Send + Sync>);
    Self { scope: Arc::downgrade(scope), data: weak }
  }
}

impl<T> BuildRef<T> {
  pub fn scope(&self) -> napi::Result<Arc<BuildScope>> {
    self.scope.upgrade().ok_or_else(|| napi::Error::from_reason(BUILD_FINISHED_ERROR))
  }

  pub fn get(&self) -> napi::Result<Arc<T>> {
    if self.scope.strong_count() == 0 {
      return Err(napi::Error::from_reason(BUILD_FINISHED_ERROR));
    }
    self.data.upgrade().ok_or_else(|| napi::Error::from_reason(BUILD_FINISHED_ERROR))
  }

  /// The address of the data, which no other data of the build has while the build runs.
  pub fn identity(&self) -> usize {
    self.data.as_ptr().addr()
  }
}

/// Converts a value that borrows from build data while the data is alive.
pub fn to_unknown<V: ToNapiValue>(env: &Env, value: V) -> napi::Result<Unknown<'_>> {
  let raw = unsafe { V::to_napi_value(env.raw(), value)? };
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw) })
}

/// The data of an output object: owned by an output that the build returned, or build data for an
/// output that a hook gets.
pub enum DataRef<T> {
  Owned(Arc<T>),
  Build(BuildRef<T>),
}

impl<T> DataRef<T> {
  pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> napi::Result<R> {
    match self {
      Self::Owned(data) => Ok(f(data)),
      Self::Build(data) => Ok(f(&*data.get()?)),
    }
  }

  pub fn identity(&self) -> usize {
    match self {
      Self::Owned(data) => Arc::as_ptr(data).addr(),
      Self::Build(data) => data.identity(),
    }
  }
}
