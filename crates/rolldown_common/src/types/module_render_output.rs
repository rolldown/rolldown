use rolldown_error::BuildDiagnostic;
use rolldown_sourcemap::SourceMap;

#[derive(Debug)]
pub struct ModuleRenderOutput {
  pub code: String,
  pub map: Option<SourceMap>,
  /// `SOURCEMAP_BROKEN` warnings from collapsing this module's sourcemap chain.
  /// Empty when the chain was collapsed without omissions, or when the map
  /// was produced without going through that collapse.
  pub warnings: Vec<BuildDiagnostic>,
  /// PoC (`chunk_ast_dce` global mode): `map` is already composed with the plugin
  /// `sourcemap_chain`s of every module it maps into, so it must not be collapsed again.
  pub map_is_final: bool,
  /// The body of a root or a member of a deferred group. `code` has its declarations.
  pub group_body: Option<Box<ModuleRenderOutput>>,
}
