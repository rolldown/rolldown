use oxc::transformer_plugins::ReplaceGlobalDefinesConfig;
use rolldown_common::{
  FlatOptions, ModuleIdx, ModuleType, ResolvedId, SourcemapChainElement, StrOrBytes,
  side_effects::HookSideEffects,
};
use rolldown_error::BuildDiagnostic;
use rolldown_plugin::SharedPluginDriver;

use crate::SharedOptions;

pub struct CreateModuleContext<'a> {
  pub stable_id: &'a str,
  pub module_idx: ModuleIdx,
  pub plugin_driver: &'a SharedPluginDriver,
  pub resolved_id: &'a ResolvedId,
  pub options: &'a SharedOptions,
  pub module_type: ModuleType,
  pub warnings: &'a mut Vec<BuildDiagnostic>,
  pub replace_global_define_config: Option<ReplaceGlobalDefinesConfig>,
  pub define_leaf_needles: &'a [String],
  pub flat_options: FlatOptions,
}

pub struct CreateModuleViewArgs {
  pub source: StrOrBytes,
  pub sourcemap_chain: Vec<SourcemapChainElement>,
  pub hook_side_effects: Option<HookSideEffects>,
  pub declared_module_size: Option<usize>,
}
