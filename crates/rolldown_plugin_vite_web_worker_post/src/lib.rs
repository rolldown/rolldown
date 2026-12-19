mod ast_visitor;

use std::borrow::Cow;

use oxc::ast::builder::AstBuilder;
use oxc::ast_visit::VisitJsMut;
use rolldown_plugin::{HookUsage, Plugin, PluginHookMeta, PluginOrder};

use crate::ast_visitor::WebWorkerPostVisitor;

#[derive(Debug)]
pub struct ViteWebWorkerPostPlugin;

impl Plugin for ViteWebWorkerPostPlugin {
  const META: rolldown_plugin::PluginMeta<'static> = rolldown_plugin::PluginMeta::builtin(
    "Rewrites import.meta to use the worker location in web worker bundles.",
  );

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-web-worker-post")
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::TransformAst
  }

  async fn transform_ast(
    &self,
    _ctx: &rolldown_plugin::PluginContext,
    mut args: rolldown_plugin::HookTransformAstArgs<'_>,
  ) -> rolldown_plugin::HookTransformAstReturn {
    // SAFETY: The visitor builds replacement nodes with the program allocator.
    unsafe { args.ast.program_cell_mut() }.with_mut(|fields| {
      let ast_builder = AstBuilder::new(fields.allocator);
      let mut visitor = WebWorkerPostVisitor::new(ast_builder);
      visitor.visit_program(fields.program);
    });
    Ok(args.ast)
  }

  fn transform_ast_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: Some(PluginOrder::Post), cache: None })
  }
}
