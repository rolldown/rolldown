//! What a build gives to JS. See
//! internal-docs/bundler-data-lifecycle/implementation.md ("Build data that hooks get").

use std::{
  any::Any,
  sync::{Arc, Mutex, Weak},
};

use arcstr::ArcStr;
use rustc_hash::FxHashMap;

/// Lives as long as one build: its plugin context meta owns it and drops it when the build
/// finishes. A plugin context or a chunking context that JS keeps holds a `Weak` to it and stops
/// working when the build finishes.
#[derive(Default)]
pub struct BuildScope {
  retained: Mutex<FxHashMap<usize, Arc<dyn Any + Send + Sync>>>,
  module_keys: Mutex<ModuleKeys>,
}

impl std::fmt::Debug for BuildScope {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("BuildScope").finish_non_exhaustive()
  }
}

impl BuildScope {
  /// Whether the build of `scope` still runs.
  pub fn is_live(scope: &Weak<Self>) -> bool {
    scope.strong_count() > 0
  }

  /// Keeps `data` until the build finishes, so data that the build frees early stays readable in
  /// later hooks of the same build, and no other data of the build gets its address.
  pub fn retain<T: Any + Send + Sync>(&self, data: &Arc<T>) {
    let key = Arc::as_ptr(data).addr();
    self
      .retained
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .entry(key)
      .or_insert_with(|| Arc::clone(data) as Arc<dyn Any + Send + Sync>);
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

#[derive(Default)]
struct ModuleKeys {
  ids: Vec<ArcStr>,
  keys: FxHashMap<ArcStr, u32>,
}

impl ModuleKeys {
  fn key(&mut self, id: &ArcStr) -> u32 {
    *self.keys.entry(id.clone()).or_insert_with(|| {
      self.ids.push(id.clone());
      u32::try_from(self.ids.len() - 1).expect("fewer than 2^32 modules")
    })
  }
}
