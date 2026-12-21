use arcstr::ArcStr;
use rolldown_common::{ImportAttributes, ModuleType};

#[derive(Debug)]
pub struct HookTransformArgs<'a> {
  pub id: &'a str,
  /// `id` without the source phase marker and import attributes.
  pub raw_id: &'a str,
  pub attributes: &'a ImportAttributes,
  /// `true` for the source phase module of `raw_id`, which `import source` imports.
  pub source_phase: bool,
  pub code: &'a ArcStr,
  pub module_type: &'a ModuleType,
}
