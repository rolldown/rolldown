use std::sync::Mutex;

use arcstr::ArcStr;
use rolldown_common::PluginIdx;
use rustc_hash::FxHashMap;

/// The hooks whose JS thread time the devtools report aggregates, in the order of the numbers
/// that the JavaScript wrappers pass (`JS_SELF_TIME_HOOKS` in
/// `packages/rolldown/src/plugin/js-self-time.ts`).
pub const JS_SELF_TIME_HOOKS: [&str; 4] = ["resolveId", "load", "transform", "renderChunk"];

#[derive(Debug, Default, Clone, Copy)]
pub struct JsSelfTime {
  pub calls: u32,
  pub micros: u64,
}

/// `(plugin, index into JS_SELF_TIME_HOOKS, module id for transform)`.
type JsSelfTimeKey = (PluginIdx, u8, Option<ArcStr>);

/// One build's JS thread time of JavaScript plugin hook calls, summed per plugin and hook, and
/// per module for `transform`.
///
/// The JS plugin wrappers measure each call and add it here through the plugin context, on the
/// JS thread. That thread is what JS-heavy builds wait for, so recording only takes a lock
/// and adds; the bundle turns the sums into `HookJsSelfTime` devtools actions on its own thread
/// when the build ends ([`Self::take`]).
/// See internal-docs/devtools/implementation.md, "JS thread self time".
#[derive(Debug, Default)]
pub struct JsSelfTimes {
  sums: Mutex<FxHashMap<JsSelfTimeKey, JsSelfTime>>,
}

impl JsSelfTimes {
  /// `hook` indexes [`JS_SELF_TIME_HOOKS`]; other values are ignored.
  pub fn record(&self, plugin_idx: PluginIdx, hook: u32, module_id: Option<ArcStr>, micros: u32) {
    let Ok(hook) = u8::try_from(hook) else { return };
    if usize::from(hook) >= JS_SELF_TIME_HOOKS.len() {
      return;
    }
    let mut sums = self.sums.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let sum = sums.entry((plugin_idx, hook, module_id)).or_default();
    sum.calls += 1;
    sum.micros += u64::from(micros);
  }

  /// Takes the sums recorded so far, as `(plugin, hook name, module id, sum)`.
  pub fn take(&self) -> Vec<(PluginIdx, &'static str, Option<ArcStr>, JsSelfTime)> {
    let sums =
      std::mem::take(&mut *self.sums.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    sums
      .into_iter()
      .map(|((plugin_idx, hook, module_id), sum)| {
        (plugin_idx, JS_SELF_TIME_HOOKS[usize::from(hook)], module_id, sum)
      })
      .collect()
  }
}
