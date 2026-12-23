mod ast_utils;
mod ast_visit;

use std::borrow::Cow;

use arcstr::ArcStr;
use oxc::ast::builder::AstBuilder;
use oxc::ast_visit::VisitJsMut;
use rolldown_common::side_effects::HookSideEffects;
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookTransformAstArgs, HookTransformAstReturn, HookUsage, Plugin,
  PluginContext, PluginHookMeta, SharedLoadPluginContext,
};

use self::ast_visit::BuildImportAnalysisVisitor;

const PRELOAD_HELPER_ID: &str = "\0vite/preload-helper.js";
const PRELOAD_THUNK_CODE: &str = "export const __vitePreloadThunk = (factory, deps, importerUrl) => __vitePreload(factory, deps, importerUrl).then((thunk) => thunk?.());";

#[derive(derive_more::Debug)]
pub struct ViteBuildImportAnalysisPlugin {
  pub preload_code: ArcStr,
  pub insert_preload: bool,
  pub render_built_url: bool,
  pub is_relative_base: bool,
}

impl Plugin for ViteBuildImportAnalysisPlugin {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-build-import-analysis")
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load | HookUsage::TransformAst
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok(
      (args.specifier == PRELOAD_HELPER_ID)
        .then_some(HookResolveIdOutput { id: args.specifier.into(), ..Default::default() }),
    )
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    Ok((args.id == PRELOAD_HELPER_ID).then_some(HookLoadOutput {
      code: arcstr::format!("{}\n{PRELOAD_THUNK_CODE}", self.preload_code),
      side_effects: Some(HookSideEffects::False),
      ..Default::default()
    }))
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform_ast(
    &self,
    ctx: &PluginContext,
    args: HookTransformAstArgs<'_>,
  ) -> HookTransformAstReturn {
    let mut ast = args.ast;
    let preload_marker_module_id = args.stable_id.to_owned();
    // SAFETY: The visitor builds replacement nodes with the program allocator.
    unsafe { ast.program_cell_mut() }.with_mut(|fields| {
      let ast_builder = AstBuilder::from_program(fields.allocator, fields.program);
      let mut visitor = BuildImportAnalysisVisitor::new(
        ast_builder,
        self.insert_preload,
        self.render_built_url,
        self.is_relative_base,
        ctx.options().format.is_esm(),
        ctx.options().experimental.is_import_attributes_enabled(),
        ctx.options().experimental.is_import_defer_enabled(),
        preload_marker_module_id,
      );
      visitor.visit_program(fields.program);
    });
    Ok(ast)
  }
}
