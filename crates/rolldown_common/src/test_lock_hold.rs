//! Debug builds only. The JS thread lock tests make a worker hold the locks that a sync plugin
//! context method takes, then call the method on the JS thread, which must wait for the worker.

use std::hash::{BuildHasher, Hash};

use dashmap::{DashMap, DashSet};

/// Runs `then` while this thread holds the write lock of every shard of `map`.
pub fn hold_shards<K: Eq + Hash, V, S: BuildHasher + Clone, R>(
  map: &DashMap<K, V, S>,
  then: impl FnOnce() -> R,
) -> R {
  let _guards: Vec<_> = map.shards().iter().map(|shard| shard.write()).collect();
  then()
}

/// Runs `then` while this thread holds the write lock of every shard of `set`.
pub fn hold_set_shards<K: Eq + Hash, S: BuildHasher + Clone, R>(
  set: &DashSet<K, S>,
  then: impl FnOnce() -> R,
) -> R {
  let _guards: Vec<_> = set.shards().iter().map(|shard| shard.write()).collect();
  then()
}
