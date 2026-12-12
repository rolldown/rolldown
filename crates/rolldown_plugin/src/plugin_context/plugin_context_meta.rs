use std::{
  any::{Any, TypeId},
  sync::{Arc, Mutex, Weak},
};

use rolldown_common::BuildScope;
use rolldown_utils::dashmap::FxDashMap;

/// The values of one build that every plugin context of the build shares. The plugin driver
/// keeps it, also when the build has no plugin.
#[derive(Debug)]
pub struct PluginContextMeta {
  inner: FxDashMap<TypeId, Arc<dyn Any + Send + Sync>>,
  /// The only strong reference to the scope of the build. [`Self::finish`] drops it.
  scope: Mutex<Option<Arc<BuildScope>>>,
  weak_scope: Weak<BuildScope>,
}

impl Default for PluginContextMeta {
  fn default() -> Self {
    let scope = Arc::new(BuildScope::default());
    let weak_scope = Arc::downgrade(&scope);
    Self { inner: FxDashMap::default(), scope: Mutex::new(Some(scope)), weak_scope }
  }
}

impl PluginContextMeta {
  pub fn insert<T: Any + Send + Sync>(&self, value: Arc<T>) {
    self.inner.insert(TypeId::of::<T>(), value);
  }

  pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
    self.inner.get(&TypeId::of::<T>()).and_then(|v| v.clone().downcast::<T>().ok())
  }

  /// The scope of the build, or `None` once the build has finished.
  pub fn scope(&self) -> Option<Arc<BuildScope>> {
    self.weak_scope.upgrade()
  }

  pub fn weak_scope(&self) -> Weak<BuildScope> {
    Weak::clone(&self.weak_scope)
  }

  /// Ends the build of these contexts: what JS keeps of it stops working, and the values of the
  /// build drop. See [`crate::PluginDriver::finish`].
  pub fn finish(&self) {
    drop(self.scope.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take());
    self.inner.clear();
  }
}
