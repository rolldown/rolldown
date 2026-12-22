use std::{borrow::Cow, path::Path, sync::Arc};

use arcstr::ArcStr;
use oxc::{
  ast_visit::VisitJs,
  codegen::Codegen,
  isolated_declarations::{IsolatedDeclarations, IsolatedDeclarationsOptions},
};
use rolldown_common::{ModuleInfo, ModuleType, NormalModule, ResolvedExternal};
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, EventKind, Severity};
use rolldown_plugin::{
  HookNoopReturn, HookUsage, Plugin, PluginContext, PluginHookMeta, PluginOrder,
};
use rolldown_utils::ecmascript::to_usv_str;
use sugar_path::SugarPath;
use type_import_visitor::TypeImportVisitor;

mod type_import_visitor;

/// The module meta key of the type-only imports of a module.
const TYPE_IMPORTS: &str = "type-imports";

#[derive(Debug, Default)]
pub struct IsolatedDeclarationPlugin {
  pub strip_internal: bool,
}

impl Plugin for IsolatedDeclarationPlugin {
  const META: rolldown_plugin::PluginMeta<'static> = rolldown_plugin::PluginMeta::builtin(
    "Generates TypeScript declaration files from individual modules.",
  );

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:isolated-declaration")
  }

  async fn transform_ast(
    &self,
    ctx: &rolldown_plugin::PluginContext,
    mut args: rolldown_plugin::HookTransformAstArgs<'_>,
  ) -> rolldown_plugin::HookTransformAstReturn {
    if matches!(args.module_type, ModuleType::Ts | ModuleType::Tsx) {
      let mut visitor = TypeImportVisitor::default();
      visitor.visit_program(args.ast.program());

      if !visitor.imported.is_empty() {
        // `module_parsed` loads them: awaiting `this.load` here hangs on an import cycle.
        let imports = visitor.imported.iter().map(|s| to_usv_str(*s)).collect::<Vec<_>>();
        ctx.set_module_meta(args.id, TYPE_IMPORTS, imports.join("\0").into_bytes());
        ctx.mark_not_cacheable(|| format!("plugin `{}` loads its type imports", self.name()));
      }

      let ret = args.ast.program_cell().with_dependent(|owner, dep| {
        IsolatedDeclarations::new(
          &owner.allocator,
          IsolatedDeclarationsOptions { strip_internal: self.strip_internal },
        )
        .build(&dep.program)
      });

      if !ret.diagnostics.is_empty() {
        Err(BatchedBuildDiagnostic::new(BuildDiagnostic::from_oxc_diagnostics(
          ret.diagnostics,
          &ArcStr::from(ret.program.source_text),
          args.id,
          Severity::Error,
          EventKind::ParseError,
        )))?;
      }

      let codegen_ret = Codegen::new().build(&ret.program);

      let mut emit_dts_path = Path::new(args.stable_id).to_path_buf();
      emit_dts_path.set_extension("d.ts");
      ctx.emit_file(
        rolldown_common::EmittedAsset {
          name: None,
          original_file_name: None,
          // TODO make sure to the .d.ts file relative to the output entry file
          file_name: Some(emit_dts_path.to_slash_lossy().into()),
          source: codegen_ret.code.into(),
          ..Default::default()
        },
        None,
        None,
      )?;
    }
    Ok(args.ast)
  }

  // The rolldown strip types at the end of the build process, make sure to run this plugin before that.
  fn transform_ast_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: Some(PluginOrder::Post), cache: None })
  }

  async fn module_parsed(
    &self,
    ctx: &PluginContext,
    module_info: Arc<ModuleInfo>,
    _normal_module: &NormalModule,
  ) -> HookNoopReturn {
    let id = module_info.id.as_str();
    if !ctx.has_module_meta_in_this_build(id, TYPE_IMPORTS) {
      return Ok(());
    }
    let Some(imports) = ctx.get_module_meta(id, TYPE_IMPORTS) else {
      return Ok(());
    };
    for specifier in std::str::from_utf8(&imports)?.split('\0') {
      let resolved_id = ctx.resolve(specifier, Some(id), None).await??;
      if matches!(resolved_id.external, ResolvedExternal::Bool(false)) {
        // Like Rollup's `this.load({ ...resolved })`: a module that this call creates starts
        // with the module options of the resolution.
        ctx
          .load(
            resolved_id.id.raw_id(),
            resolved_id.attributes.clone(),
            false,
            resolved_id.side_effects,
            resolved_id.module_def_format,
            false,
            resolved_id.module_options_receipt,
          )
          .await?;
      }
    }
    Ok(())
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::TransformAst | HookUsage::ModuleParsed
  }
}
