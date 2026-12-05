use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use arcstr::ArcStr;
use rolldown_sourcemap::SourceMap;
use string_wizard::{Hires, MagicString, SourceMapOptions};

use crate::PluginIdx;

#[derive(Debug, Clone)]
pub enum SourcemapChainElement {
  /// A string representing the URL of an external source map.
  Transform((PluginIdx, SourceMap)),
  /// A transform hook returned a native MagicString. The sourcemap worker
  /// generates the map, unless a later hook's `getCombinedSourcemap` needs it
  /// first.
  MagicString((PluginIdx, Arc<PendingSourcemap>)),
  /// An inline source map represented as a JSON string.
  Load(SourceMap),
  /// A transform hook returned code without a sourcemap, even if the code did not change.
  Omitted { plugin_idx: PluginIdx, plugin_name: ArcStr },
  /// A transform hook returned changed code together with an explicit
  /// `map: null`.
  Null { plugin_idx: PluginIdx, original_content: ArcStr },
}

/// The sourcemap of a native MagicString, generated on first use.
///
/// The JS thread never waits for another thread here. That matters because
/// the JS thread may be the main thread of a browser page, where waiting
/// traps. While the module's transform hooks run, only the JS thread can reach
/// it, through `getCombinedSourcemap`. After the last hook has returned, the
/// plugin driver hands it to the sourcemap worker, and the persistent cache may
/// read it on a Tokio thread when it saves the module. One of these two threads
/// may wait for the other, which is fine on them. The worker is joined before
/// the rest of the build reads it.
#[derive(Debug)]
pub struct PendingSourcemap {
  source: ArcStr,
  /// Taken by the first `get`, so the MagicString is dropped once the map exists.
  magic_string: Mutex<Option<MagicString<'static>>>,
  map: OnceLock<SourceMap>,
}

impl PendingSourcemap {
  pub fn new(source: ArcStr, magic_string: MagicString<'static>) -> Self {
    Self { source, magic_string: Mutex::new(Some(magic_string)), map: OnceLock::new() }
  }

  pub fn get(&self) -> &SourceMap {
    self.map.get_or_init(|| {
      // Only this initializer locks it, and only one initializer runs at a time.
      let mut magic_string = self
        .magic_string
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .expect("PendingSourcemap: the MagicString is only taken by the first `get`");
      // A line-level map loses every column and name behind it once the chain is composed, so
      // the default keeps the word boundaries. The `hires` option of the MagicString overrides
      // it.
      magic_string.source_map(SourceMapOptions {
        source: self.source.as_str().into(),
        hires: magic_string.hires().unwrap_or(Hires::Boundary),
        ..Default::default()
      })
    })
  }

  pub fn is_generated(&self) -> bool {
    self.map.get().is_some()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn get_generates_the_map_once_and_drops_the_magic_string() {
    let mut magic_string = MagicString::new("const a = 1;\n");
    magic_string.prepend("// header\n");
    // Without a `hires` option on the MagicString, the map keeps the word boundaries.
    let expected = magic_string
      .source_map(SourceMapOptions {
        source: "a.js".into(),
        hires: Hires::Boundary,
        ..Default::default()
      })
      .to_json_string();
    let pending = PendingSourcemap::new("a.js".into(), magic_string);

    assert!(!pending.is_generated());
    let first = pending.get();
    assert_eq!(first.to_json_string(), expected);
    assert!(pending.is_generated());
    assert!(std::ptr::eq(first, pending.get()));
    assert!(pending.magic_string.lock().unwrap().is_none());
  }
}
