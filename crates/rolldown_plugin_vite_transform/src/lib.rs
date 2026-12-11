mod utils;

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use oxc::codegen::{Codegen, CodegenOptions, CodegenReturn, CommentOptions};
use oxc::diagnostics::Severity as OxcSeverity;
use oxc::parser::{ParseOptions, Parser};
use oxc::transformer::Transformer;
use rolldown_common::{BundlerTransformOptions, LogWithoutPlugin, ModuleType};
use rolldown_ecmascript::semantic_builder_for_transform;
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, EventKind, Severity};
use rolldown_plugin::{
  HookTransformOutputMap, HookUsage, Plugin, PluginHookMeta, SharedTransformPluginContext,
};
use rolldown_utils::{concat_string, pattern_filter::StringOrRegex, url::clean_url};

#[derive(Debug, Default)]
pub struct ViteTransformPlugin {
  pub root: PathBuf,
  pub include: Vec<StringOrRegex>,
  pub exclude: Vec<StringOrRegex>,
  pub jsx_refresh_include: Vec<StringOrRegex>,
  pub jsx_refresh_exclude: Vec<StringOrRegex>,
  pub jsx_inject: Option<String>,
  pub is_server_consumer: bool,
  pub sourcemap: bool,
  pub transform_options: BundlerTransformOptions,
  pub resolver: oxc_resolver::Resolver,
}

impl ViteTransformPlugin {
  pub fn new_resolver(yarn_pnp: bool, tsconfig: Option<PathBuf>) -> oxc_resolver::Resolver {
    oxc_resolver::Resolver::new(oxc_resolver::ResolveOptions {
      tsconfig: Some(tsconfig.map_or(oxc_resolver::TsconfigDiscovery::AutoStrict, |config_file| {
        oxc_resolver::TsconfigDiscovery::Manual(oxc_resolver::TsconfigOptions {
          config_file,
          references: oxc_resolver::TsconfigReferences::Auto,
        })
      })),
      yarn_pnp,
      ..Default::default()
    })
  }
}

/// only handle ecma like syntax, `jsx`,`tsx`,`ts`
impl Plugin for ViteTransformPlugin {
  const META: rolldown_plugin::PluginMeta<'static> = rolldown_plugin::PluginMeta::builtin(
    "Transforms JavaScript, TypeScript and JSX with Oxc for Vite.",
  );

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-transform")
  }

  async fn transform(
    &self,
    ctx: SharedTransformPluginContext,
    args: &rolldown_plugin::HookTransformArgs<'_>,
  ) -> rolldown_plugin::HookTransformReturn {
    let cwd = self.root.to_string_lossy();
    let extension = Path::new(args.id).extension().map(|s| s.to_string_lossy());
    let extension = extension.as_ref().map(|s| clean_url(s));
    let module_type = extension.map(ModuleType::from_str_with_fallback);
    if !self.filter(args.id, &cwd, module_type.as_ref()) {
      return Ok(None);
    }

    let (source_type, transform_options) =
      self.get_modified_transform_options(&ctx, args.id, &cwd, extension, args.code)?;

    let allocator = oxc::allocator::Allocator::default();
    let ret = Parser::new(&allocator, args.code, source_type)
      .with_options(ParseOptions { preserve_parens: false, ..ParseOptions::default() })
      .parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
      Err(BatchedBuildDiagnostic::new(BuildDiagnostic::from_oxc_diagnostics(
        ret.diagnostics,
        args.code,
        args.id,
        Severity::Error,
        EventKind::ParseError,
      )))?;
    }

    let mut program = ret.program;
    let scoping = semantic_builder_for_transform().build(&program).semantic.into_scoping();
    let transformer = Transformer::new(&allocator, Path::new(args.id), &transform_options);
    let transformer_return = transformer.build_with_scoping(scoping, &mut program);
    let diagnostics = transformer_return.diagnostics;
    if diagnostics.has_errors() {
      return Err(
        BatchedBuildDiagnostic::new(BuildDiagnostic::from_oxc_diagnostics(
          diagnostics.into_iter().filter(|d| d.severity == OxcSeverity::Error),
          args.code,
          args.id,
          Severity::Error,
          EventKind::ParseError,
        ))
        .into(),
      );
    }
    // The transformer also reports warnings (e.g. unsupported syntax for the target).
    // They should not fail the build.
    for warning in diagnostics {
      ctx.warn(LogWithoutPlugin {
        message: warning.message.to_string(),
        id: Some(args.id.to_string()),
        code: Some(EventKind::ToleratedTransform.to_string()),
        ..Default::default()
      });
    }

    let CodegenReturn { mut code, map, .. } = Codegen::new()
      .with_options(CodegenOptions {
        comments: CommentOptions { normal: false, ..CommentOptions::default() },
        source_map_path: self.sourcemap.then(|| args.id.into()),
        ..CodegenOptions::default()
      })
      .build(&program);

    if let Some(inject) = &self.jsx_inject {
      code = concat_string!(inject, ";", code);
    }

    Ok(Some(rolldown_plugin::HookTransformOutput {
      map: if let Some(map) = map {
        map.into_owned().into()
      } else {
        HookTransformOutputMap::Omitted
      },
      code: Some(code),
      module_type: Some(ModuleType::Js),
      ..Default::default()
    }))
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  // The result depends on the code, the options and the tsconfig. `get_modified_transform_options`
  // makes the tsconfig a transform dependency with `add_watch_file`.
  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }
}
