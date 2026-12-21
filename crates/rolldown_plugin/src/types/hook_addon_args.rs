use rolldown_common::RenderedChunk;

/// Addon hooks: `banner`, `footer`, `intro`, `outro`
#[derive(Debug)]
pub struct HookAddonArgs {
  pub chunk: RenderedChunk,
}
