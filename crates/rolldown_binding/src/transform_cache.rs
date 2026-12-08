use std::{
  path::{Path, PathBuf},
  sync::Arc,
};

use dashmap::Entry;
use napi_derive::napi;
use oxc_resolver::{
  ResolveError, ResolveOptions, Resolver, TsConfig, TsconfigDiscovery, TsconfigOptions,
  TsconfigReferences,
};
use rolldown_utils::dashmap::FxDashMap;

#[napi]
#[derive(Clone)]
pub struct TsconfigCache {
  resolver: Arc<Resolver>,
  /// The resolver of async `transform()` tasks. On wasm the sync calls on the JS thread must not
  /// share one with them: a task reads files while it fills a resolver cache entry, and in a
  /// browser page a worker's file read waits for the main thread.
  #[cfg(target_family = "wasm")]
  task_resolver: Arc<Resolver>,
  cache: Arc<FxDashMap<PathBuf, Arc<TsConfig>>>,
}

#[napi]
impl TsconfigCache {
  /// Create a new transform cache with auto or manual tsconfig discovery enabled.
  #[napi(constructor)]
  pub fn new(yarn_pnp: bool, path_to_tsconfig: Option<String>) -> Self {
    let options = ResolveOptions {
      tsconfig: Some(path_to_tsconfig.map_or(TsconfigDiscovery::AutoStrict, |config_file| {
        TsconfigDiscovery::Manual(TsconfigOptions {
          config_file: PathBuf::from(config_file),
          references: TsconfigReferences::Auto,
        })
      })),
      yarn_pnp,
      ..Default::default()
    };
    Self {
      #[cfg(target_family = "wasm")]
      task_resolver: Arc::new(Resolver::new(options.clone())),
      resolver: Arc::new(Resolver::new(options)),
      cache: Arc::default(),
    }
  }

  /// Clear the cache.
  ///
  /// Call this when tsconfig files have changed to ensure fresh resolution.
  #[napi]
  pub fn clear(&self) {
    self.resolver.clear_cache();
    #[cfg(target_family = "wasm")]
    self.task_resolver.clear_cache();
    self.cache.clear();
  }

  /// Get the number of cached entries.
  #[napi]
  pub fn size(&self) -> u32 {
    u32::try_from(self.cache.len()).unwrap_or(u32::MAX)
  }
}

impl TsconfigCache {
  /// The cache for an async `transform()` task.
  #[cfg(target_family = "wasm")]
  #[must_use]
  pub fn for_task(&self) -> Self {
    Self { resolver: Arc::clone(&self.task_resolver), ..self.clone() }
  }

  /// The cache for an async `transform()` task.
  #[cfg(not(target_family = "wasm"))]
  #[must_use]
  pub fn for_task(&self) -> Self {
    self.clone()
  }

  /// Find and cache tsconfig for a given file path.
  ///
  /// Returns None if no tsconfig is found for the file.
  pub fn find_tsconfig(&self, file_path: &Path) -> Result<Option<Arc<TsConfig>>, ResolveError> {
    let tsconfig_result = self.resolver.find_tsconfig(file_path);
    match tsconfig_result {
      Ok(Some(arc_tsconfig)) => {
        let cache_key = arc_tsconfig.path.clone();

        match self.cache.entry(cache_key) {
          Entry::Occupied(entry) => Ok(Some(Arc::clone(entry.get()))),
          Entry::Vacant(vacant_entry) => {
            vacant_entry.insert(Arc::clone(&arc_tsconfig));
            Ok(Some(arc_tsconfig))
          }
        }
      }
      Ok(None) | Err(_) => tsconfig_result,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_cache_creation() {
    let cache = TsconfigCache::new(false, None);
    assert_eq!(cache.size(), 0);
  }

  #[test]
  fn test_cache_clear() {
    let cache = TsconfigCache::new(false, None);
    cache.clear();
    assert_eq!(cache.size(), 0);
  }
}
