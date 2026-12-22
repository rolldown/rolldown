mod ast_visit;
mod dynamic_import_to_glob;
mod utils;

use std::{borrow::Cow, pin::Pin, sync::Arc};

use oxc::ast_visit::VisitJs;
use rolldown_error::{Diagnostic, DiagnosticOptions};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookTransformOutput, HookTransformOutputMap, HookUsage, LogWithoutPlugin,
  Plugin, PluginContext, PluginHookMeta, SharedLoadPluginContext,
};
use rolldown_plugin_utils::parse_program;
use rolldown_std_utils::relative_path_as_js_specifier;
use rolldown_utils::pattern_filter::StringOrRegex;
use sugar_path::SugarPath as _;

pub const DYNAMIC_IMPORT_HELPER: &str = "\0rolldown_dynamic_import_helper.js";

pub type ResolverFn = dyn Fn(String, String) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send>>
  + Send
  + Sync;

#[derive(derive_more::Debug, Default)]
pub struct ViteDynamicImportVarsPlugin {
  pub sourcemap: bool,
  pub include: Vec<StringOrRegex>,
  pub exclude: Vec<StringOrRegex>,
  #[debug(skip)]
  pub resolver: Option<Arc<ResolverFn>>,
}

impl Plugin for ViteDynamicImportVarsPlugin {
  const META: rolldown_plugin::PluginMeta<'static> = rolldown_plugin::PluginMeta::builtin(
    "Expands variable dynamic imports into a set of matching modules.",
  );

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-dynamic-import-vars")
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load | HookUsage::Transform
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok((args.specifier == DYNAMIC_IMPORT_HELPER).then_some(HookResolveIdOutput {
      id: arcstr::literal!(DYNAMIC_IMPORT_HELPER),
      ..Default::default()
    }))
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    Ok((args.id == DYNAMIC_IMPORT_HELPER).then_some(HookLoadOutput {
      code: arcstr::literal!(include_str!("dynamic-import-helper.js")),
      description: Some(arcstr::literal!(
        "Looks up the module matched by a variable dynamic import."
      )),
      ..Default::default()
    }))
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform(
    &self,
    ctx: rolldown_plugin::SharedTransformPluginContext,
    args: &rolldown_plugin::HookTransformArgs<'_>,
  ) -> rolldown_plugin::HookTransformReturn {
    if !self.filter(args.id, ctx.cwd()) {
      return Ok(None);
    }
    if utils::has_dynamic_import(args.code) {
      let mut visitor = ast_visit::DynamicImportVarsVisit {
        ctx: &ctx,
        source_text: args.code,
        root: ctx.cwd(),
        id: args.id,
        need_helper: false,
        vite_ignored_starts: Vec::default(),
        async_imports: Vec::default(),
        magic_string: None,
        warnings: Vec::new(),
      };
      {
        let allocator = oxc::allocator::Allocator::default();
        let Some(parser_ret) = parse_program(&allocator, args.code, args.module_type, args.id)?
        else {
          return Ok(None);
        };
        visitor.visit_program(&parser_ret.program);
      }

      if !visitor.async_imports.is_empty()
        && let Some(resolver) = &self.resolver
      {
        // Rolldown cannot see what the resolver reads.
        ctx.mark_not_cacheable(|| format!("`{}` called its `resolver` callback", self.name()));
        let importer = args.id.as_path().parent().unwrap();
        for import in std::mem::take(&mut visitor.async_imports) {
          if let Some(id) = resolver(import.glob, args.id.to_string()).await.ok().flatten() {
            let id = relative_path_as_js_specifier(id, importer);
            if id == "." {
              continue;
            }

            let Some(index) = memchr::memchr(b'*', id.as_bytes()) else {
              continue;
            };
            visitor.rewrite(
              import.span,
              import.source_span,
              &import.options,
              import.first_quasi_len,
              &id[..index],
              &id,
              import.defer,
            );
          }
        }
      }

      if let Some(mut magic_string) = visitor.magic_string {
        let warnings = visitor.warnings;
        if !warnings.is_empty() && ctx.options().on_log.is_some() {
          let diagnostic_options = DiagnosticOptions { cwd: ctx.cwd().clone() };
          let diagnostics: Vec<_> = warnings
            .iter()
            .map(|warning| warning.to_diagnostic_with(&diagnostic_options))
            .collect();
          let rendered =
            Diagnostic::render_batch(&diagnostics, rolldown_error::stderr_supports_color());
          for (warning, rendered) in warnings.iter().zip(rendered) {
            ctx.warn(LogWithoutPlugin::from_rendered(warning, rendered));
          }
        }
        if visitor.need_helper {
          magic_string.prepend(format!(
            "import __variableDynamicImportRuntimeHelper from \"{DYNAMIC_IMPORT_HELPER}\";"
          ));
        }
        return Ok(Some(HookTransformOutput {
          code: Some(magic_string.to_string()),
          map: HookTransformOutputMap::from_if_enabled(self.sourcemap, || {
            magic_string.source_map(string_wizard::SourceMapOptions {
              hires: string_wizard::Hires::Boundary,
              source: args.id.into(),
              ..Default::default()
            })
          }),
          ..Default::default()
        }));
      }
    }
    Ok(None)
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }
}
