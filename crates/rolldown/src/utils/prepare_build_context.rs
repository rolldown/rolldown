use std::{borrow::Cow, path::Path, sync::Arc};

use arcstr::ArcStr;
use itertools::Either;
use oxc::{transformer::EngineTargets, transformer_plugins::InjectGlobalVariablesConfig};
use rolldown_common::{
  AttachDebugInfo, CodeSplittingMode, GlobalsOutputOption, InjectImport, InlineCommonChunksOptions,
  JsxOptions, JsxPreset, LegalComments, ManualCodeSplittingOptions, MinifyOptions, ModuleType,
  NormalizedBundlerOptions, NormalizedInlineCommonChunksOptions, OutputFormat, Platform,
  PreserveEntrySignatures, RawTransformOptions, TransformOptions, TreeshakeOptions, TsConfig,
  merge_transform_options_with_tsconfig, normalize_optimization_option, options_cache_hash,
};
use rolldown_error::{BuildDiagnostic, BuildResult, InvalidOptionType};
use rolldown_fs::{OsFileSystem, OxcResolverFileSystem as _};
use rolldown_resolver::Resolver;
use rolldown_utils::ecmascript::is_validate_identifier_name;
use rustc_hash::{FxHashMap, FxHashSet};
use sugar_path::SugarPath;

use crate::{SharedResolver, utils::determine_minify_internal_exports_default};

pub struct PrepareBuildContext {
  pub fs: OsFileSystem,
  pub resolver: SharedResolver<OsFileSystem>,
  pub options: Arc<NormalizedBundlerOptions>,
  pub warnings: Vec<BuildDiagnostic>,
  /// `Some` only when `experimental.cache` is set.
  pub options_cache_hash: Option<u128>,
  /// `resolve.symlinks`, which the resolver takes. The cache ignores `assumeUnchanged` when it
  /// is `false`.
  pub resolve_symlinks: bool,
}

pub fn has_non_recursive_dependency_capture(options: &ManualCodeSplittingOptions) -> bool {
  match &options.groups {
    Some(groups) if !groups.is_empty() => groups.iter().any(|group| {
      !group
        .include_dependencies_recursively
        .or(options.include_dependencies_recursively)
        .unwrap_or(true)
    }),
    // Without groups, the global option alone decides, defaulting to `true`.
    _ => !options.include_dependencies_recursively.unwrap_or(true),
  }
}

fn verify_raw_options(
  raw_options: &crate::BundlerOptions,
  strict_execution_order: bool,
) -> BuildResult<Vec<BuildDiagnostic>> {
  let mut warnings: Vec<BuildDiagnostic> = Vec::new();
  let mut errors: Vec<BuildDiagnostic> = Vec::new();

  if raw_options.dir.is_some() && raw_options.file.is_some() {
    warnings.push(
      BuildDiagnostic::invalid_option(InvalidOptionType::InvalidOutputDirOption)
        .with_severity_warning(),
    );
  }

  // `output.file` must contain a final file-name component. Values like `""`, `"/"`,
  // `"."`, `".."`, or any path ending in `..` make `Path::file_name()` return `None`,
  // which would otherwise panic later when deriving the chunk basename.
  if let Some(file) = raw_options.file.as_ref()
    && Path::new(file).file_name().is_none()
  {
    errors.push(BuildDiagnostic::invalid_option(InvalidOptionType::OutputFileWithoutName(
      file.clone(),
    )));
  }

  if let Some(entity) = raw_options.context.as_ref() {
    if !is_validate_identifier_name(entity) {
      warnings.push(
        BuildDiagnostic::invalid_option(InvalidOptionType::InvalidContext(entity.clone()))
          .with_severity_warning(),
      );
    }
  }

  // Dev mode only supports ESM output. See internal-docs/dev-engine/implementation.md.
  if let Some(format @ (OutputFormat::Cjs | OutputFormat::Iife | OutputFormat::Umd)) =
    raw_options.format
    && raw_options.experimental.as_ref().is_some_and(|experimental| experimental.dev_mode.is_some())
  {
    errors.push(BuildDiagnostic::invalid_option(InvalidOptionType::UnsupportedDevModeFormat(
      format.to_string(),
    )));
  }

  if let Some(format @ (OutputFormat::Umd | OutputFormat::Iife)) = raw_options.format {
    if matches!(
      &raw_options.code_splitting,
      Some(CodeSplittingMode::Bool(true) | CodeSplittingMode::Advanced(_))
    ) {
      warnings.push(
        BuildDiagnostic::invalid_option(InvalidOptionType::UnsupportedCodeSplittingFormat(
          format.to_string(),
        ))
        .with_severity_warning(),
      );
    }
  }

  if matches!(&raw_options.code_splitting, Some(CodeSplittingMode::Bool(false))) {
    if let Some(input) = &raw_options.input
      && input.len() > 1
    {
      errors.push(BuildDiagnostic::invalid_option(
        InvalidOptionType::CodeSplittingDisabledWithMultipleInputs,
      ));
    }
    if matches!(raw_options.preserve_modules, Some(true)) {
      errors.push(BuildDiagnostic::invalid_option(
        InvalidOptionType::CodeSplittingDisabledWithPreserveModules,
      ));
    }
    // `codeSplitting: false` and the object form (manual groups) are mutually exclusive
    // by construction, so a "disabled + groups" conflict can no longer be expressed.
  }

  // Manual chunk grouping arrives via the merged `codeSplitting` object form (`Advanced`).
  let manual_code_splitting = match &raw_options.code_splitting {
    Some(CodeSplittingMode::Advanced(options)) => Some(options),
    _ => None,
  };
  if let Some(manual_code_splitting) = manual_code_splitting {
    let has_groups = manual_code_splitting.groups.as_ref().is_some_and(|groups| !groups.is_empty());

    if !has_groups {
      let mut specified_options = Vec::new();
      if manual_code_splitting.min_share_count.is_some() {
        specified_options.push("minShareCount".to_string());
      }
      if manual_code_splitting.min_size.is_some() {
        specified_options.push("minSize".to_string());
      }
      if manual_code_splitting.max_size.is_some() {
        specified_options.push("maxSize".to_string());
      }
      if manual_code_splitting.min_module_size.is_some() {
        specified_options.push("minModuleSize".to_string());
      }
      if manual_code_splitting.max_module_size.is_some() {
        specified_options.push("maxModuleSize".to_string());
      }
      if manual_code_splitting.include_dependencies_recursively.is_some() {
        specified_options.push("includeDependenciesRecursively".to_string());
      }

      if !specified_options.is_empty() {
        warnings.push(
          BuildDiagnostic::invalid_option(InvalidOptionType::ManualCodeSplittingWithoutGroups(
            specified_options,
          ))
          .with_severity_warning(),
        );
      }
    }

    if let Some(signature) = raw_options.preserve_entry_signatures
      && (matches!(signature, PreserveEntrySignatures::ExportsOnly)
        || !strict_execution_order && matches!(signature, PreserveEntrySignatures::Strict))
      && has_non_recursive_dependency_capture(manual_code_splitting)
    {
      errors.push(BuildDiagnostic::invalid_option(
        InvalidOptionType::IncludeDependenciesRecursivelyWithConflictPreserveEntrySignatures(
          signature.to_string(),
        ),
      ));
    }

    if let Some(inline_common_chunks) = &manual_code_splitting.experimental_inline_common_chunks {
      verify_inline_common_chunks_options(raw_options, inline_common_chunks, &mut errors);
    }
  }

  if errors.is_empty() { Ok(warnings) } else { Err(errors.into()) }
}

/// `inlineChunks` only works on one output shape. Any other shape is a
/// configuration error, so `maxSize > 0` either applies the selection rules or fails, never
/// silently does nothing. See internal-docs/inline-common-chunks/design.md.
fn verify_inline_common_chunks_options(
  raw_options: &crate::BundlerOptions,
  options: &InlineCommonChunksOptions,
  errors: &mut Vec<BuildDiagnostic>,
) {
  if let Some(max_duplicated_size) = options.max_duplicated_size
    && !inline_common_chunks_max_size_is_valid(max_duplicated_size)
  {
    errors.push(BuildDiagnostic::invalid_option(
      InvalidOptionType::InlineCommonChunksInvalidMaxDuplicatedSize(
        max_duplicated_size.to_string(),
      ),
    ));
  }
  let max_size = match options.max_size {
    None => return,
    Some(max_size) => {
      if !inline_common_chunks_max_size_is_valid(max_size) {
        errors.push(BuildDiagnostic::invalid_option(
          InvalidOptionType::InlineCommonChunksInvalidMaxSize(max_size.to_string()),
        ));
        return;
      }
      max_size
    }
  };
  if max_size == 0.0 {
    return;
  }
  let mut require = |condition: bool, requirement: &'static str| {
    if !condition {
      errors.push(BuildDiagnostic::invalid_option(
        InvalidOptionType::InlineCommonChunksRequirement(requirement),
      ));
    }
  };
  require(
    matches!(raw_options.format.unwrap_or(OutputFormat::Esm), OutputFormat::Esm),
    "`output.format` to be `'es'`",
  );
  require(
    raw_options.strict_execution_order != Some(false),
    "`output.strictExecutionOrder` not to be `false` (when omitted, it is turned on)",
  );
  require(
    matches!(
      raw_options.preserve_entry_signatures,
      Some(PreserveEntrySignatures::False | PreserveEntrySignatures::ExportsOnly)
    ),
    "`preserveEntrySignatures` to be explicitly set to `false` to allow removing unused entry exports or to `'exports-only'` to preserve them",
  );
  require(raw_options.preserve_modules != Some(true), "`output.preserveModules` to be off");
  let experimental = raw_options.experimental.as_ref();
  require(
    experimental.is_none_or(|experimental| !experimental.is_on_demand_wrapping_enabled()),
    "`experimental.onDemandWrapping` to be off",
  );
}

/// A non-negative safe integer or positive infinity. `f64` is what the
/// binding hands over, so the check is done on the raw number rather than after a lossy cast.
fn inline_common_chunks_max_size_is_valid(max_size: f64) -> bool {
  const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
  max_size == f64::INFINITY
    || (max_size.is_finite()
      && max_size >= 0.0
      && max_size.fract() == 0.0
      && max_size <= MAX_SAFE_INTEGER)
}

#[expect(clippy::too_many_lines)] // This function is long, but it's mostly just mapping values
pub fn prepare_build_context(
  mut raw_options: crate::BundlerOptions,
) -> BuildResult<PrepareBuildContext> {
  let inline_common_chunks = match &raw_options.code_splitting {
    Some(CodeSplittingMode::Advanced(options)) => options
      .experimental_inline_common_chunks
      .as_ref()
      .filter(|options| options.max_size.unwrap_or(0.0) > 0.0),
    _ => None,
  };
  // Inline common chunks require strict order and enable it when the option is omitted.
  let strict_execution_order =
    raw_options.strict_execution_order.unwrap_or(inline_common_chunks.is_some());
  let mut warnings = verify_raw_options(&raw_options, strict_execution_order)?;

  // Validation rejects invalid sizes. Positive infinity saturates during the casts.
  #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
  let inline_common_chunks =
    inline_common_chunks.map(|options| NormalizedInlineCommonChunksOptions {
      max_size: options.max_size.unwrap_or(0.0) as usize,
      max_duplicated_size: options.max_duplicated_size.map_or(50 * 1024, |size| size as u64),
      exclude: options.exclude.clone().unwrap_or_default(),
    });

  if !strict_execution_order
    && raw_options
      .experimental
      .as_ref()
      .is_some_and(rolldown_common::ExperimentalOptions::is_on_demand_wrapping_enabled)
  {
    warnings.push(
      BuildDiagnostic::invalid_option(
        InvalidOptionType::OnDemandWrappingWithoutStrictExecutionOrder,
      )
      .with_severity_warning(),
    );
  }

  let format = raw_options.format.unwrap_or(crate::OutputFormat::Esm);

  // Decompose the merged `codeSplitting` option into the gate (`code_splitting`) and the
  // grouping config (`manual_code_splitting`). The raw option may carry the object form
  // (`Advanced`) mirroring the public JS `codeSplitting: { groups, ... }`; the normalized
  // layer keeps them as two separate fields.
  let (raw_code_splitting_mode, manual_code_splitting) = match raw_options.code_splitting.take() {
    Some(CodeSplittingMode::Advanced(options)) => (CodeSplittingMode::Bool(true), Some(options)),
    Some(mode @ CodeSplittingMode::Bool(_)) => (mode, None),
    None => (CodeSplittingMode::default(), None),
  };

  let preserve_entry_signatures = if let Some(manual_code_splitting) = &manual_code_splitting
    && has_non_recursive_dependency_capture(manual_code_splitting)
    && raw_options.preserve_entry_signatures.is_none()
  {
    warnings.push(
      BuildDiagnostic::invalid_option(
        InvalidOptionType::IncludeDependenciesRecursivelyWithImplicitPreserveEntrySignatures,
      )
      .with_severity_warning(),
    );
    PreserveEntrySignatures::AllowExtension
  } else {
    raw_options.preserve_entry_signatures.unwrap_or_default()
  };

  let platform = raw_options.platform.unwrap_or(match format {
    OutputFormat::Cjs => Platform::Node,
    OutputFormat::Esm | OutputFormat::Iife | OutputFormat::Umd => Platform::Browser,
  });

  let raw_minify = raw_options.minify.unwrap_or_default();

  let mut raw_define = raw_options.define.unwrap_or_default();
  if matches!(platform, Platform::Browser) && !raw_define.contains_key("process.env.NODE_ENV") {
    if raw_minify.is_production() {
      raw_define.insert("process.env.NODE_ENV".to_string(), "'production'".to_string());
    } else {
      raw_define.insert("process.env.NODE_ENV".to_string(), "'development'".to_string());
    }
  }

  let define = raw_define.into_iter().collect();

  // Take out resolve options
  let mut raw_resolve = std::mem::take(&mut raw_options.resolve).unwrap_or_default();

  // https://github.com/evanw/esbuild/blob/ea453bf687c8e5cf3c5f11aae372c5ca33be0c98/pkg/api/api_impl.go#L1403-L1405
  // https://github.com/evanw/esbuild/commit/5abe0715f9be662b182989d2f38a44c7c8b28a2d
  if raw_resolve.condition_names.is_none() && matches!(platform, Platform::Browser | Platform::Node)
  {
    raw_resolve.condition_names = Some(vec!["module".to_string()]);
  }

  let mut module_types: FxHashMap<Cow<'static, str>, ModuleType> = FxHashMap::from(
    [
      ("js".into(), ModuleType::Js),
      ("mjs".into(), ModuleType::Js),
      ("cjs".into(), ModuleType::Js),
      ("jsx".into(), ModuleType::Jsx),
      ("ts".into(), ModuleType::Ts),
      ("mts".into(), ModuleType::Ts),
      ("cts".into(), ModuleType::Ts),
      ("tsx".into(), ModuleType::Tsx),
      ("json".into(), ModuleType::Json),
      ("txt".into(), ModuleType::Text),
      ("css".into(), ModuleType::Css),
    ]
    .into_iter()
    .collect(),
  );

  if let Some(user_defined_loaders) = raw_options.module_types {
    user_defined_loaders.into_iter().for_each(|(ext, value)| {
      let stripped = ext.strip_prefix('.').map(ToString::to_string).unwrap_or(ext);
      module_types.insert(Cow::Owned(stripped), value);
    });
  }

  let globals = raw_options.globals.unwrap_or(GlobalsOutputOption::FxHashMap(FxHashMap::default()));
  let generated_code = raw_options.generated_code.unwrap_or_default();

  let oxc_inject_global_variables_config = InjectGlobalVariablesConfig::new(
    raw_options
      .inject
      .as_ref()
      .map(|raw_injects| raw_injects.iter().map(InjectImport::to_oxc).collect())
      .unwrap_or_default(),
  );

  let mut clean_dir = raw_options.clean_dir.unwrap_or(false);

  let mut raw_treeshake = raw_options.treeshake;
  let mut experimental = raw_options.experimental.unwrap_or_default();
  if experimental.dev_mode.is_some() {
    experimental.incremental_build = Some(true);
    // Dev mode requires treeshaking to be disabled.
    raw_treeshake = TreeshakeOptions::Boolean(false);
    // Dev rebuilds write only the changed chunks, so cleaning the output
    // directory would delete chunks the browser can still ask for.
    clean_dir = false;
    // Dev mode has no HMR support for `import defer` yet. Each deferred import becomes a normal
    // import, with a warning (`pre_process_ecma_ast`).
    experimental.import_defer = Some(false);
  }
  if matches!(raw_treeshake, TreeshakeOptions::Boolean(false)) {
    // Lazy barrel leaves out imports that only unused statements read. Without treeshaking those
    // statements stay in the output.
    experimental.lazy_barrel = Some(false);
  }

  if experimental.attach_debug_info.is_none() {
    experimental.attach_debug_info = Some(AttachDebugInfo::Simple);
  }

  let code_splitting = match format {
    OutputFormat::Umd | OutputFormat::Iife => CodeSplittingMode::Bool(false),
    _ => raw_code_splitting_mode,
  };

  // If the `file` is provided, use the parent directory of the file as the `out_dir`.
  // Otherwise, use the `dir` if provided, or default to `dist`.
  let out_dir = raw_options.file.as_ref().map_or_else(
    || raw_options.dir.clone().unwrap_or_else(|| "dist".to_string()),
    |file| {
      Path::new(file.as_str())
        .parent()
        .map(|parent| parent.to_string_lossy().to_string())
        .unwrap_or_default()
    },
  );
  let cwd =
    raw_options.cwd.unwrap_or_else(|| std::env::current_dir().expect("Failed to get current dir"));
  let normalized_cwd = cwd.normalize().into_owned();

  let tsconfig = raw_options.tsconfig.map(|tsconfig| tsconfig.with_base(&cwd)).unwrap_or_default();
  // The resolver takes `raw_resolve` and `tsconfig`, so keep copies for the options hash.
  let cache_hash_inputs =
    experimental.cache.is_some().then(|| (raw_resolve.clone(), tsconfig.clone()));
  let yarn_pnp = raw_resolve.yarn_pnp.unwrap_or(false);
  let fs = OsFileSystem::new(yarn_pnp);
  let resolver = Arc::new(Resolver::new(fs.clone(), cwd.clone(), platform, &tsconfig, raw_resolve));

  let transform_options = {
    let mut raw_transform_options = raw_options.transform.unwrap_or_default();

    let target = match &raw_transform_options.target {
      Some(Either::Left(target)) => EngineTargets::from_target(target),
      Some(Either::Right(targets)) => EngineTargets::from_target_list(targets),
      None => Ok(EngineTargets::default()),
    }
    .map_err(|message| {
      let hint = message
        .contains("Invalid target")
        .then(|| "Rolldown only supports ES2015 (ES6) and later.".to_owned());
      BuildDiagnostic::bundler_initialize_error(message, hint)
    })?;

    let mut jsx_preset = JsxPreset::Enable;
    if let Some(Either::Left(jsx_str)) = &mut raw_transform_options.jsx {
      match jsx_str.as_str() {
        "react" => {
          raw_transform_options.jsx = Some(Either::Right(JsxOptions {
            runtime: Some(String::from("classic")),
            ..Default::default()
          }));
        }
        "react-jsx" => {
          raw_transform_options.jsx = Some(Either::Right(JsxOptions::default()));
        }
        // Keep JSX syntax as-is in the output (parser enabled, transformer disabled)
        "preserve" => jsx_preset = JsxPreset::Preserve,
        // Disable JSX parser and transformer entirely - will error if JSX syntax is encountered
        "disable" => {
          jsx_preset = JsxPreset::Disable;
          "preserve".clone_into(jsx_str);
        }
        _ => {
          Err(BuildDiagnostic::bundler_initialize_error(
            format!("Invalid jsx option: `{jsx_str}`."),
            Some(
              "Valid options are `false | 'react' | 'react-jsx' | 'preserve'`, or jsx options."
                .to_owned(),
            ),
          ))?;
        }
      }
    }

    // Create TransformOptions based on tsconfig mode:
    // - Manual/Auto(true): Raw mode, resolves the tsconfig per file
    // - Auto(false): Normal mode without tsconfig
    match tsconfig {
      TsConfig::Manual(_) | TsConfig::Auto(true) => Box::new(TransformOptions::new_raw(
        RawTransformOptions::new(
          raw_transform_options,
          Arc::new(resolver.clone_default_resolver()),
        ),
        target,
        jsx_preset,
      )),
      TsConfig::Auto(false) => Box::new(TransformOptions::new(
        merge_transform_options_with_tsconfig(raw_transform_options, None, &mut warnings)?,
        target,
        jsx_preset,
      )),
    }
  };

  let mut normalized = NormalizedBundlerOptions {
    input: raw_options.input.unwrap_or_default(),
    external: raw_options.external.unwrap_or_default(),
    treeshake: raw_treeshake.into_normalized_options(),
    platform,
    name: raw_options.name,
    entry_filenames: raw_options.entry_filenames.unwrap_or_else(|| "[name].js".to_string().into()),
    chunk_filenames: raw_options
      .chunk_filenames
      .unwrap_or_else(|| "[name]-[hash].js".to_string().into()),
    asset_filenames: raw_options
      .asset_filenames
      .unwrap_or_else(|| "assets/[name]-[hash][extname]".to_string().into()),
    sanitize_filename: raw_options.sanitize_filename.unwrap_or_default(),
    banner: raw_options.banner,
    footer: raw_options.footer,
    post_banner: raw_options.post_banner,
    post_footer: raw_options.post_footer,
    intro: raw_options.intro,
    outro: raw_options.outro,
    es_module: raw_options.es_module.unwrap_or_default(),
    dir: raw_options.dir,
    out_dir,
    file: raw_options.file,
    charset: raw_options.charset.unwrap_or_default(),
    format,
    exports: raw_options.exports.unwrap_or(crate::OutputExports::Auto),
    hash_characters: raw_options.hash_characters.unwrap_or(crate::HashCharacters::Base64),
    globals,
    paths: raw_options.paths,
    generated_code,
    sourcemap: raw_options.sourcemap,
    sourcemap_base_url: raw_options.sourcemap_base_url,
    sourcemap_ignore_list: raw_options.sourcemap_ignore_list,
    sourcemap_path_transform: raw_options.sourcemap_path_transform,
    sourcemap_debug_ids: raw_options.sourcemap_debug_ids.unwrap_or(false),
    sourcemap_exclude_sources: raw_options.sourcemap_exclude_sources.unwrap_or(false),
    sourcemap_filenames: raw_options.sourcemap_filenames,
    shim_missing_exports: raw_options.shim_missing_exports.unwrap_or(false),
    module_types,
    experimental,
    profiler_names: raw_options.profiler_names.unwrap_or(false),
    // Use placeholder for minify options at first
    minify: MinifyOptions::Disabled,
    define,
    inject: raw_options.inject.unwrap_or_default(),
    oxc_inject_global_variables_config,
    extend: raw_options.extend.unwrap_or(false),
    external_live_bindings: raw_options.external_live_bindings.unwrap_or(true),
    code_splitting,
    dynamic_import_in_cjs: raw_options.dynamic_import_in_cjs.unwrap_or(true),
    manual_code_splitting,
    inline_common_chunks,
    checks: raw_options.checks.unwrap_or_default().into(),
    watch: raw_options.watch.unwrap_or_default(),
    legal_comments: raw_options.legal_comments.unwrap_or(LegalComments::Inline),
    comments: {
      let mut comments = raw_options.comments.unwrap_or_default();
      // When `comments` option is not explicitly set, `legalComments` can override `comments.legal`
      if raw_options.comments.is_none() {
        if let Some(legal) = raw_options.legal_comments {
          comments.legal = matches!(legal, LegalComments::Inline);
        }
      }
      comments
    },
    drop_labels: FxHashSet::from_iter(raw_options.drop_labels.unwrap_or_default()),
    keep_names: raw_options.keep_names.unwrap_or_default(),
    polyfill_require: raw_options.polyfill_require.unwrap_or(true),
    plugin_timings: raw_options.plugin_timings,
    transform_options,
    make_absolute_externals_relative: raw_options
      .make_absolute_externals_relative
      .unwrap_or_default(),
    invalidate_js_side_cache: raw_options.invalidate_js_side_cache,
    reset_js_module_options: raw_options.reset_js_module_options,
    create_js_module_options: raw_options.create_js_module_options,
    log_level: raw_options.log_level,
    on_log: raw_options.on_log,
    preserve_modules: raw_options.preserve_modules.unwrap_or_default(),
    virtual_dirname: raw_options
      .virtual_dirname
      .map(ArcStr::from)
      .unwrap_or_else(|| arcstr::literal!("_virtual")),
    preserve_modules_root: raw_options.preserve_modules_root.map(|preserve_modules_root| {
      let p = Path::new(&preserve_modules_root);
      cwd.join(p).normalize().to_string_lossy().to_string()
    }),
    cwd,
    normalized_cwd,
    preserve_entry_signatures,
    devtools: raw_options.devtools.is_some(),
    optimization: normalize_optimization_option(raw_options.optimization, platform),
    top_level_var: raw_options.top_level_var.unwrap_or(false),
    minify_internal_exports: raw_options
      .minify_internal_exports
      .unwrap_or_else(|| determine_minify_internal_exports_default(Some(format), &raw_minify)),
    clean_dir,
    context: raw_options.context.unwrap_or_default(),
    strict_execution_order,
    strict: raw_options.strict.unwrap_or_default(),
  };

  normalized.minify = raw_minify.normalize(&normalized);

  let resolve_symlinks =
    cache_hash_inputs.as_ref().is_none_or(|(resolve, _)| resolve.symlinks.unwrap_or(true));
  let options_cache_hash = cache_hash_inputs
    .map(|(resolve, tsconfig)| options_cache_hash(&normalized, &resolve, &tsconfig));

  Ok(PrepareBuildContext {
    fs,
    resolver,
    options: Arc::new(normalized),
    warnings,
    options_cache_hash,
    resolve_symlinks,
  })
}

#[cfg(test)]
mod tests {
  use rolldown_common::{DevModeOptions, ExperimentalOptions};

  #[test]
  fn dev_mode_forces_incompatible_options_off() {
    let ctx = super::prepare_build_context(crate::BundlerOptions {
      clean_dir: Some(true),
      experimental: Some(ExperimentalOptions {
        dev_mode: Some(DevModeOptions::default()),
        import_defer: Some(true),
        ..Default::default()
      }),
      ..Default::default()
    })
    .unwrap();
    assert!(!ctx.options.clean_dir);
    assert!(ctx.options.experimental.is_incremental_build_enabled());
    assert!(!ctx.options.experimental.is_lazy_barrel_enabled());
    assert!(ctx.options.treeshake.is_none());
    assert!(!ctx.options.experimental.is_import_defer_enabled());
  }
}
