use arcstr::ArcStr;
use rolldown_common::{ModuleType, side_effects::HookSideEffects};
use rolldown_sourcemap::SourceMap;

#[derive(Debug, Default)]
pub struct HookLoadOutput {
  pub code: ArcStr,
  pub description: Option<ArcStr>,
  pub map: Option<SourceMap>,
  pub side_effects: Option<HookSideEffects>,
  /// The module's size, used instead of the length of its code.
  pub declared_module_size: Option<usize>,
  pub module_type: Option<ModuleType>,
}
