use std::{borrow::Cow, path::Path};

use json_escape_simd::escape;
use oxc::{
  semantic::{Scoping, SymbolId},
  span::SourceType as OxcSourceType,
};
use oxc_str::CompactStr;
use rolldown_common::{
  ConstExportMeta, ModuleDefFormat, ModuleId, ModuleType, NormalizedBundlerOptions,
  RUNTIME_MODULE_KEY, StrOrBytes, parse_json_to_ecma_ast,
};
use rolldown_ecmascript::{EcmaAst, EcmaCompiler};
use rolldown_error::{BuildDiagnostic, BuildResult, EventKindSwitcher};
use rolldown_plugin::HookTransformAstArgs;
use rolldown_utils::mime::guess_mime;
use rustc_hash::FxHashMap;
use sugar_path::SugarPath as _;

use super::pre_process_ecma_ast::PreProcessEcmaAst;

use crate::types::{module_factory::CreateModuleContext, oxc_parse_type::OxcParseType};

#[inline]
fn pure_esm_js_oxc_source_type(module_def_format: ModuleDefFormat) -> OxcSourceType {
  let default_source_type = OxcSourceType::default();
  debug_assert!(default_source_type.is_javascript());
  debug_assert!(!default_source_type.is_jsx());
  match module_def_format {
    ModuleDefFormat::Cjs | ModuleDefFormat::Cts => default_source_type.with_commonjs(true),
    ModuleDefFormat::EsmMjs | ModuleDefFormat::EsmMts | ModuleDefFormat::EsmPackageJson => {
      default_source_type.with_module(true)
    }
    ModuleDefFormat::CjsPackageJson | ModuleDefFormat::Unknown => {
      // treat unknown format as ESM for now: https://github.com/rolldown/rolldown/issues/7009
      default_source_type.with_module(true)
    }
  }
}

pub struct ParseToEcmaAstResult {
  pub ast: EcmaAst,
  pub scoping: Scoping,
  /// The extra symbol capacity that the final semantic build requested for facade symbols. See
  /// [`crate::ast_scanner::facade_symbol_reserve`].
  pub facade_symbol_reserve: u32,
  pub has_lazy_export: bool,
  pub warnings: Vec<BuildDiagnostic>,
  /// Whether JSX syntax should be preserved in the output, determined per-module
  /// during transformation based on the resolved tsconfig.
  pub preserve_jsx: bool,
  /// Enum member constant values, keyed by the symbol of a top-level enum → member name → value.
  /// Used by the finalizer to inline cross-module enum member accesses (e.g., `Direction.Up` → `0`).
  pub enum_member_value_map: FxHashMap<SymbolId, FxHashMap<CompactStr, ConstExportMeta>>,
}

pub fn parse_to_ecma_ast_sync(
  ctx: &CreateModuleContext<'_>,
  source: StrOrBytes,
) -> BuildResult<ParseToEcmaAstResult> {
  debug_assert_eq!(ctx.plugin_driver.order_by_transform_ast_meta.len(), 0);
  let CreateModuleContext {
    options,
    stable_id,
    resolved_id,
    module_type,
    replace_global_define_config,
    ..
  } = ctx;

  let path = Path::new(resolved_id.id.raw_id());
  let (has_lazy_export, source, parsed_type) =
    pre_process_source(path, source, module_type, options)?;
  let oxc_source_type =
    compute_oxc_source_type(resolved_id.module_def_format, &parsed_type, options);
  let ecma_ast = parse_raw_ecma_ast(resolved_id.id.as_str(), source, module_type, oxc_source_type)?;

  let is_local_project_file = is_local_project_file(&resolved_id.id, &options.normalized_cwd);
  let should_warn_on_invalid_annotation =
    options.checks.contains(EventKindSwitcher::InvalidAnnotation) && is_local_project_file;

  PreProcessEcmaAst::default().build(
    ecma_ast,
    stable_id,
    &resolved_id.id,
    should_warn_on_invalid_annotation,
    &parsed_type,
    replace_global_define_config.as_ref(),
    ctx.define_leaf_needles,
    options,
    has_lazy_export,
  )
}

fn compute_oxc_source_type(
  module_def_format: ModuleDefFormat,
  parsed_type: &OxcParseType,
  options: &NormalizedBundlerOptions,
) -> OxcSourceType {
  let default = pure_esm_js_oxc_source_type(module_def_format);
  match parsed_type {
    OxcParseType::Js => default,
    OxcParseType::Jsx => default.with_jsx(!options.transform_options.is_jsx_disabled()),
    OxcParseType::Ts => default.with_typescript(true),
    OxcParseType::Tsx => {
      default.with_typescript(true).with_jsx(!options.transform_options.is_jsx_disabled())
    }
  }
}

fn parse_raw_ecma_ast(
  id: &str,
  source: Cow<'static, str>,
  module_type: &ModuleType,
  oxc_source_type: OxcSourceType,
) -> BuildResult<EcmaAst> {
  Ok(match module_type {
    ModuleType::Json => parse_json_to_ecma_ast(&source).map_err(|e| {
      let line = e.line() - 1;
      let column = e.column().saturating_sub(1);
      BuildDiagnostic::json_parse(
        id.into(),
        source.as_ref().into(),
        line,
        column,
        e.to_string().into(),
      )
    })?,
    ModuleType::Dataurl | ModuleType::Base64 | ModuleType::Text => {
      EcmaCompiler::parse_expr_as_program(id, source, oxc_source_type)?
    }
    _ => EcmaCompiler::parse(id, source, oxc_source_type)?,
  })
}

pub async fn parse_to_ecma_ast(
  ctx: &CreateModuleContext<'_>,
  source: StrOrBytes,
) -> BuildResult<ParseToEcmaAstResult> {
  if ctx.plugin_driver.order_by_transform_ast_meta.is_empty() {
    return parse_to_ecma_ast_sync(ctx, source);
  }
  let CreateModuleContext {
    options,
    stable_id,
    resolved_id,
    module_type,
    plugin_driver,
    replace_global_define_config,
    ..
  } = ctx;

  let path = Path::new(resolved_id.id.raw_id());

  let (has_lazy_export, source, parsed_type) =
    pre_process_source(path, source, module_type, options)?;

  let oxc_source_type =
    compute_oxc_source_type(resolved_id.module_def_format, &parsed_type, options);
  let mut ecma_ast =
    parse_raw_ecma_ast(resolved_id.id.as_str(), source, module_type, oxc_source_type)?;

  if !plugin_driver.order_by_transform_ast_meta.is_empty() {
    ecma_ast = plugin_driver
      .transform_ast(HookTransformAstArgs {
        ast: ecma_ast,
        id: resolved_id.id.as_str(),
        stable_id,
        module_type,
      })
      .await?;
  }

  let is_local_project_file = is_local_project_file(&resolved_id.id, &options.normalized_cwd);
  let should_warn_on_invalid_annotation =
    options.checks.contains(EventKindSwitcher::InvalidAnnotation) && is_local_project_file;

  PreProcessEcmaAst::default().build(
    ecma_ast,
    stable_id,
    &resolved_id.id,
    should_warn_on_invalid_annotation,
    &parsed_type,
    replace_global_define_config.as_ref(),
    ctx.define_leaf_needles,
    options,
    has_lazy_export,
  )
}

fn is_local_project_file(id: &ModuleId, normalized_cwd: &Path) -> bool {
  if id.is_in_node_modules() {
    return false;
  }

  id.as_path().is_some_and(|path| {
    let s = id.as_str();
    if !s.contains("/.") && !s.contains("\\.") {
      path.starts_with(normalized_cwd)
    } else {
      path.normalize().starts_with(normalized_cwd)
    }
  })
}

fn pre_process_source(
  path: &Path,
  source: StrOrBytes,
  module_type: &ModuleType,
  options: &NormalizedBundlerOptions,
) -> BuildResult<(bool, Cow<'static, str>, OxcParseType)> {
  let has_lazy_export = matches!(
    module_type,
    ModuleType::Json | ModuleType::Text | ModuleType::Base64 | ModuleType::Dataurl
  );

  let source = match module_type {
    ModuleType::Js | ModuleType::Jsx | ModuleType::Ts | ModuleType::Tsx | ModuleType::Json => {
      Cow::Owned(source.try_into_string()?)
    }
    ModuleType::Css => {
      unreachable!("CSS modules should error before reaching parse_to_ecma_ast")
    }
    ModuleType::Text => {
      let text = source.try_into_string()?;
      // Strip UTF-8 BOM if present
      let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
      Cow::Owned(escape(text))
    }
    ModuleType::Asset => {
      return Err(anyhow::format_err!(
        "Encountered a module with type `asset` during AST parsing. \
         Modules with type `asset` must be handled by the builtin AssetModulePlugin before this stage; \
         please check your plugin and loader configuration."
      ))?;
    }
    ModuleType::Base64 => {
      let encoded = rolldown_utils::base64::to_standard_base64(source.as_bytes());
      Cow::Owned(escape(&encoded))
    }
    ModuleType::Dataurl => {
      let data = source.as_bytes();
      let guessed_mime = guess_mime(path, data)?;
      let dataurl = rolldown_utils::dataurl::encode_as_shortest_dataurl(&guessed_mime, data);
      Cow::Owned(escape(&dataurl))
    }
    ModuleType::Binary => {
      let encoded = rolldown_utils::base64::to_standard_base64(source.as_bytes());
      let to_binary = match options.platform {
        rolldown_common::Platform::Node => "__toBinaryNode",
        _ => "__toBinary",
      };
      Cow::Owned(rolldown_utils::concat_string!(
        "import {",
        to_binary,
        "} from '",
        RUNTIME_MODULE_KEY,
        "'; export default ",
        to_binary,
        "('",
        encoded,
        "')"
      ))
    }
    ModuleType::Empty => Cow::Borrowed(""),
    ModuleType::Copy => {
      return Err(anyhow::format_err!(
        "Encountered a module with type `copy` during AST parsing. \
         Modules with type `copy` must be handled by the builtin CopyModulePlugin before this stage; \
         please check your plugin and loader configuration."
      ))?;
    }
    ModuleType::Custom(custom_type) => {
      // TODO: should provide friendly error message to say that this type is not supported by rolldown.
      // Users should handle this type in load/transform hooks
      return Err(anyhow::format_err!("Unknown module type: {custom_type}"))?;
    }
  };

  Ok((has_lazy_export, source, module_type.into()))
}

#[cfg(test)]
mod tests {
  use rolldown_common::ModuleId;
  use sugar_path::SugarPath as _;

  use super::is_local_project_file;

  #[test]
  fn parent_dir_cannot_escape_cwd() {
    let cwd = std::env::current_dir().unwrap().join("project");
    let normalized_cwd = cwd.normalize();
    let id = ModuleId::new(cwd.join("src/../../dependency.js").to_string_lossy().into_owned());

    assert!(!is_local_project_file(&id, normalized_cwd.as_ref()));
  }

  #[test]
  fn node_modules_component_is_excluded() {
    let cwd = std::env::current_dir().unwrap().join("project");
    let normalized_cwd = cwd.normalize();
    let id = ModuleId::new(cwd.join("node_modules/pkg/index.js").to_string_lossy().into_owned());

    assert!(!is_local_project_file(&id, normalized_cwd.as_ref()));
  }
}
