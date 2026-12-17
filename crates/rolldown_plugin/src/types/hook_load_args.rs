use rolldown_common::{ImportAttributes, ModuleIdx};

#[derive(Debug)]
pub struct HookLoadArgs<'a> {
  pub id: &'a str,
  /// `id` without the source phase marker and import attributes.
  pub raw_id: &'a str,
  pub attributes: &'a ImportAttributes,
  /// `true` for the source phase module of `raw_id`, which `import source` imports.
  pub source_phase: bool,
  pub module_idx: ModuleIdx,
}
