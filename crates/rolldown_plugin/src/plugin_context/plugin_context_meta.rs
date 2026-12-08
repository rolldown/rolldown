use std::{
  any::{Any, TypeId},
  sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
  },
};

use rolldown_utils::dashmap::FxDashMap;

#[derive(Debug, Default)]
pub struct PluginContextMeta {
  inner: FxDashMap<TypeId, Arc<dyn Any + Send + Sync>>,
  finished: AtomicBool,
}

impl PluginContextMeta {
  pub fn insert<T: Any + Send + Sync>(&self, value: Arc<T>) {
    self.inner.insert(TypeId::of::<T>(), value);
  }

  pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
    self.inner.get(&TypeId::of::<T>()).and_then(|v| v.clone().downcast::<T>().ok())
  }

  /// Ends the build of these contexts: a context that JS keeps stops working, and the values of
  /// the build drop. See [`crate::PluginDriver::finish`].
  pub fn finish(&self) {
    self.finished.store(true, Ordering::Release);
    self.inner.clear();
  }

  pub fn is_finished(&self) -> bool {
    self.finished.load(Ordering::Acquire)
  }

  pub fn get_or_insert_with<T: Any + Send + Sync>(&self, init: impl FnOnce() -> Arc<T>) -> Arc<T> {
    let value = Arc::clone(self.inner.entry(TypeId::of::<T>()).or_insert_with(|| init()).value());
    value.downcast::<T>().expect("the entry of `T` holds a `T`")
  }
}
