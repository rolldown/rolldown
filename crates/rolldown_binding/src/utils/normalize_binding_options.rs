use super::normalize_binding_transform_options;
use crate::options::BindingGeneratedCodeOptions;
use crate::options::binding_manual_code_splitting_options::{
  BindingChunkingContext, BindingManualCodeSplittingOptions, BindingMatchGroupTest,
};
use crate::options::{
  AssetFileNamesOutputOption, BindingOnLog, ChunkFileNamesOutputOption, SanitizeFileName,
  SourcemapIgnoreListOutputOption,
};
use crate::types::binding_plugin_timings::BindingPluginTimingsMeasurement;
use crate::types::binding_string_or_regex::{
  BindingStringOrRegex, bindingify_string_or_regex_array,
};
use crate::{
  options::binding_inject_import::normalize_binding_inject_import,
  types::{
    js_callback::{JsCallbackExt, JsCallbackResultExt},
    js_callback_release::{JsCallbackRelease, UntrackedJsCallback},
  },
};
#[cfg_attr(target_family = "wasm", allow(unused))]
use crate::{
  options::plugin::JsPlugin,
  types::{
    binding_rendered_chunk::BindingRenderedChunk,
    build_scope::{BuildRef, BuildScope},
    js_callback::MaybeAsyncJsCallbackExt,
  },
};
use napi::bindgen_prelude::{Either, Either3, FnArgs};
use oxc::{codegen::LegalComment, transformer::EngineTargets};
use oxc_minify_napi::LegalCommentsMode;
use rolldown::{
  AddonOutputOption, AssetFilenamesOutputOption, BundlerConfig, BundlerOptions,
  ChunkFilenamesOutputOption, CodeSplittingMode, EsModuleFlag, HashCharacters,
  InlineCommonChunksOptions, IsExternal, ManglePropertiesPattern, ManglePropertiesPatterns,
  ManualCodeSplittingOptions, MatchGroup, MatchGroupName, ModuleType, OptimizationOption,
  OutputCharset, OutputExports, OutputFormat, Platform, PluginTimingsOption, RawCompressOptions,
  RawMangleOptions, RawManglePropertiesOptions, RawMinifyOptions, RawMinifyOptionsDetailed,
  SanitizeFilename, StrictMode, TsConfig,
};
use rolldown_common::GeneratedCodeOptions;
use rolldown_common::ModuleTag;
use rolldown_plugin::__inner::SharedPluginable;
use rolldown_utils::indexmap::FxIndexMap;
use rolldown_utils::rustc_hash::FxHashMapExt;
use rustc_hash::FxHashMap;
use std::path::PathBuf;
use url::Url;

use std::sync::Arc;

fn normalize_generated_code_option(
  value: BindingGeneratedCodeOptions,
) -> napi::Result<GeneratedCodeOptions> {
  let v = match value.preset {
    Some(s) if s == "es5" => GeneratedCodeOptions::es5(),
    Some(s) if s == "es2015" => GeneratedCodeOptions::es2015(),
    Some(s) => {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("Invalid preset for `generatedCode` option: {s}"),
      ));
    }
    None => GeneratedCodeOptions::default(),
  };
  Ok(GeneratedCodeOptions { symbols: value.symbols.unwrap_or(v.symbols) })
}

fn normalize_addon_option(
  addon_option: Option<crate::options::AddonOutputOption>,
  name: &'static str,
  callbacks: &JsCallbackRelease,
) -> Option<AddonOutputOption> {
  addon_option.map(move |value| match value {
    // Static string - no JS function call needed
    Either::A(string) => AddonOutputOption::String(Some(string)),
    // Dynamic function
    Either::B(fn_js) => {
      let fn_js = callbacks.track(fn_js);
      AddonOutputOption::Fn(Arc::new(move |chunk| {
        let fn_js = fn_js.clone();
        Box::pin(async move {
          // No build scope reaches an output option, so the chunk is readable during this call.
          let scope = Arc::new(BuildScope::default());
          let chunk = BindingRenderedChunk::new(BuildRef::new(&scope, chunk));
          let result = fn_js.await_call(FnArgs { data: (chunk,) }).await;
          drop(scope);
          result.context(name).map_err(anyhow::Error::from)
        })
      }))
    }
  })
}

fn normalize_chunk_file_names_option(
  option: Option<ChunkFileNamesOutputOption>,
  name: &'static str,
  callbacks: &JsCallbackRelease,
) -> napi::Result<Option<ChunkFilenamesOutputOption>> {
  option
    .map(move |value| match value {
      Either::A(str) => Ok(ChunkFilenamesOutputOption::String(str)),
      Either::B(func) => {
        let func = callbacks.track(func);
        Ok(ChunkFilenamesOutputOption::Fn(Arc::new(move |chunk| {
          let func = func.clone();
          let chunk = (chunk.clone().into(),);
          Box::pin(async move {
            func
              .invoke_async(FnArgs { data: chunk })
              .await
              .context(name)
              .map_err(anyhow::Error::from)
          })
        })))
      }
    })
    .transpose()
}

fn normalize_sanitize_filename(
  option: Option<SanitizeFileName>,
  callbacks: &JsCallbackRelease,
) -> napi::Result<Option<SanitizeFilename>> {
  option
    .map(move |value| match value {
      Either::A(value) => Ok(SanitizeFilename::Boolean(value)),
      Either::B(func) => {
        let func = callbacks.track(func);
        Ok(SanitizeFilename::Fn(Arc::new(move |name| {
          let func = func.clone();
          let name = name.to_string();
          Box::pin(async move {
            func
              .invoke_async(FnArgs { data: (name,) })
              .await
              .context("sanitizeFileName option")
              .map_err(anyhow::Error::from)
          })
        })))
      }
    })
    .transpose()
}

fn normalize_asset_file_names_option(
  option: Option<AssetFileNamesOutputOption>,
  callbacks: &JsCallbackRelease,
) -> napi::Result<Option<AssetFilenamesOutputOption>> {
  option
    .map(move |value| match value {
      Either::A(str) => Ok(AssetFilenamesOutputOption::String(str)),
      Either::B(func) => {
        let func = callbacks.track(func);
        Ok(AssetFilenamesOutputOption::Fn(Arc::new(move |asset| {
          let func = func.clone();
          let asset = (asset.clone().into(),);
          Box::pin(async move {
            func
              .invoke_async(FnArgs { data: asset })
              .await
              .context("assetFileNames option")
              .map_err(anyhow::Error::from)
          })
        })))
      }
    })
    .transpose()
}

fn normalize_globals_option(
  option: Option<crate::options::GlobalsOutputOption>,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown_common::GlobalsOutputOption> {
  option.map(move |value| match value {
    Either::A(hash_map) => rolldown_common::GlobalsOutputOption::FxHashMap(hash_map),
    Either::B(func) => {
      let func = callbacks.track(func);
      rolldown_common::GlobalsOutputOption::Fn(Arc::new(move |name| {
        let func = func.clone();
        let name = name.to_string();
        Box::pin(async move {
          func
            .invoke_async((name,).into())
            .await
            .context("globals option")
            .map_err(anyhow::Error::from)
        })
      }))
    }
  })
}

fn normalize_paths_option(
  option: Option<crate::options::PathsOutputOption>,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown_common::PathsOutputOption> {
  option.map(move |value| match value {
    Either::A(hash_map) => rolldown_common::PathsOutputOption::FxHashMap(hash_map),
    Either::B(func) => {
      let func = callbacks.track(func);
      rolldown_common::PathsOutputOption::Fn(Arc::new(move |id| {
        let func = func.clone();
        let id = id.to_string();
        Box::pin(async move {
          func.invoke_async((id,).into()).await.context("paths option").map_err(anyhow::Error::from)
        })
      }))
    }
  })
}

fn napi_compress_options_to_raw_compress_options(
  options: oxc_minify_napi::CompressOptions,
) -> Result<RawCompressOptions, String> {
  let oxc_minify_napi::CompressOptions {
    target,
    drop_console,
    drop_debugger,
    unused,
    keep_names,
    join_vars,
    sequences,
    drop_labels,
    max_iterations,
    treeshake,
  } = options;
  Ok(RawCompressOptions {
    target: target
      .map(|t| -> Result<EngineTargets, String> {
        match t {
          Either::A(s) => Ok(EngineTargets::from_target(&s)?),
          Either::B(list) => Ok(EngineTargets::from_target_list(&list)?),
        }
      })
      .transpose()?,
    drop_console,
    drop_debugger,
    join_vars,
    sequences,
    unused: unused
      .map(|u| {
        Ok(match u {
          Either::A(true) => oxc::minifier::CompressOptionsUnused::Remove,
          Either::A(false) => oxc::minifier::CompressOptionsUnused::Keep,
          Either::B(s) => match s.as_str() {
            "keep_assign" => oxc::minifier::CompressOptionsUnused::KeepAssign,
            _ => return Err(format!("Invalid unused option: `{s}`.")),
          },
        })
      })
      .transpose()?,
    keep_names: keep_names.as_ref().map(Into::into),
    treeshake: treeshake.as_ref().map(TryFrom::try_from).transpose()?,
    drop_labels: drop_labels.map(|labels| labels.into_iter().collect()),
    max_iterations,
  })
}

fn normalize_external_option(
  external: Option<
    Either<
      Vec<BindingStringOrRegex>,
      UntrackedJsCallback<FnArgs<(String, Option<String>, bool)>, bool>,
    >,
  >,
  callbacks: &JsCallbackRelease,
) -> Option<IsExternal> {
  external.map(|external| match external {
    Either::A(patterns) => IsExternal::StringOrRegex(bindingify_string_or_regex_array(patterns)),
    Either::B(is_external) => {
      let is_external = callbacks.track(is_external);
      IsExternal::Fn(Some(Arc::new(move |source, importer, is_resolved| {
        let source = source.to_string();
        let importer = importer.map(ToString::to_string);
        let is_external = is_external.clone();
        Box::pin(async move {
          is_external
            .invoke_async((source.clone(), importer, is_resolved).into())
            .await
            .context("external option")
            .map_err(anyhow::Error::from)
        })
      })))
    }
  })
}

fn normalize_plugin_timings_option(
  plugin_timings: Option<UntrackedJsCallback<(), BindingPluginTimingsMeasurement>>,
  callbacks: &JsCallbackRelease,
) -> Option<PluginTimingsOption> {
  plugin_timings.map(|ts_fn| {
    let ts_fn = callbacks.track(ts_fn);
    PluginTimingsOption::new(move || {
      let ts_fn = ts_fn.clone();
      Box::pin(async move {
        ts_fn
          .invoke_async(())
          .await
          .context("pluginTimings option")
          .map(Into::into)
          .map_err(anyhow::Error::from)
      })
    })
  })
}

fn normalize_sourcemap_ignore_list_option(
  sourcemap_ignore_list: Option<SourcemapIgnoreListOutputOption>,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown::SourceMapIgnoreList> {
  sourcemap_ignore_list.map(|option| match option {
    Either3::A(bool_val) => rolldown::SourceMapIgnoreList::from_bool(bool_val),
    Either3::B(string_or_regex) => {
      rolldown::SourceMapIgnoreList::from_string_or_regex(string_or_regex.inner())
    }
    Either3::C(ts_fn) => {
      let ts_fn = callbacks.track(ts_fn);
      rolldown::SourceMapIgnoreList::new(Arc::new(move |sources, sourcemap_path| {
        let ts_fn = ts_fn.clone();
        let sourcemap_path = sourcemap_path.to_string();
        Box::pin(async move {
          ts_fn
            .invoke_async((sources, sourcemap_path).into())
            .await
            .context("sourcemapIgnoreList option")
            .map_err(anyhow::Error::from)
            .map(|flags| flags.iter().map(|flag| *flag != 0).collect())
        })
      }))
    }
  })
}

fn normalize_sourcemap_path_transform_option(
  sourcemap_path_transform: Option<UntrackedJsCallback<FnArgs<(Vec<String>, String)>, Vec<String>>>,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown::SourceMapPathTransform> {
  sourcemap_path_transform.map(|ts_fn| {
    let ts_fn = callbacks.track(ts_fn);
    rolldown::SourceMapPathTransform::new(Arc::new(move |sources, sourcemap_path| {
      let ts_fn = ts_fn.clone();
      let sourcemap_path = sourcemap_path.to_string();
      Box::pin(async move {
        ts_fn
          .invoke_async((sources, sourcemap_path).into())
          .await
          .context("sourcemapPathTransform option")
          .map_err(anyhow::Error::from)
      })
    }))
  })
}

fn normalize_invalidate_js_side_cache_option(
  invalidate_js_side_cache: Option<UntrackedJsCallback>,
  error_context: &'static str,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown::InvalidateJsSideCache> {
  invalidate_js_side_cache.map(|ts_fn| {
    let ts_fn = callbacks.track(ts_fn);
    rolldown::InvalidateJsSideCache::new(Arc::new(move || {
      let ts_fn = ts_fn.clone();
      Box::pin(async move {
        ts_fn.invoke_async(()).await.context(error_context).map_err(anyhow::Error::from)
      })
    }))
  })
}

fn normalize_reset_js_module_options_option(
  reset_js_module_options: Option<UntrackedJsCallback<FnArgs<(Option<Vec<String>>,)>, ()>>,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown::ResetJsModuleOptions> {
  reset_js_module_options.map(|ts_fn| {
    let ts_fn = callbacks.track(ts_fn);
    rolldown::ResetJsModuleOptions::new(Arc::new(move |module_ids| {
      let ts_fn = ts_fn.clone();
      Box::pin(async move {
        ts_fn
          .invoke_async(FnArgs { data: (module_ids,) })
          .await
          .context("resetJsModuleOptions option")
          .map_err(anyhow::Error::from)
      })
    }))
  })
}

fn normalize_create_js_module_options_option(
  create_js_module_options: Option<
    UntrackedJsCallback<FnArgs<(String, Option<u32>, Option<String>, Option<String>)>, ()>,
  >,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown::CreateJsModuleOptions> {
  create_js_module_options.map(|ts_fn| {
    let ts_fn = callbacks.track(ts_fn);
    rolldown::CreateJsModuleOptions::new(Arc::new(move |module_id, receipt, meta, own_meta| {
      let ts_fn = ts_fn.clone();
      Box::pin(async move {
        ts_fn
          .invoke_async(FnArgs { data: (module_id, receipt, meta, own_meta) })
          .await
          .context("createJsModuleOptions option")
          .map_err(anyhow::Error::from)
      })
    }))
  })
}

fn normalize_on_log_option(
  on_log: BindingOnLog,
  callbacks: &JsCallbackRelease,
) -> Option<rolldown::OnLog> {
  on_log.map(|ts_fn| {
    let ts_fn = callbacks.track(ts_fn);
    rolldown::OnLog::new(Arc::new(move |level, log| {
      // Enqueue the JS callback at call time; the returned future only waits for its result.
      let result = ts_fn.invoke_eager((level.to_string(), log.into()).into());
      Box::pin(async move { result.await.context("onLog option").map_err(anyhow::Error::from) })
    }))
  })
}

/// One `test`-shaped matcher: a string or `RegExp` becomes a regex; a function is the batched
/// shim the JS side wrapped around the user's per-id predicate.
fn normalize_match_group_test(
  test: BindingMatchGroupTest,
  regex_label: &str,
  callback_context: &'static str,
  callbacks: &JsCallbackRelease,
) -> napi::Result<rolldown::MatchGroupTest> {
  match test {
    Either::A(reg) => Ok(rolldown::MatchGroupTest::Regex(reg.try_into().map_err(|err| {
      napi::Error::from_reason(format!("Invalid regex in {regex_label}: {err}"))
    })?)),
    Either::B(func) => {
      let func = callbacks.track(func);
      Ok(rolldown::MatchGroupTest::Function(Arc::new(move |module_ids: Vec<String>| {
        let func = func.clone();
        Box::pin(async move {
          func
            .invoke_async((module_ids,).into())
            .await
            .context(callback_context)
            .map_err(anyhow::Error::from)
            .map(|flags| flags.iter().map(|flag| *flag != 0).collect())
        })
      })))
    }
  }
}

fn normalize_code_splitting(
  manual_code_splitting: Option<BindingManualCodeSplittingOptions>,
  inline_dynamic_imports: Option<bool>,
  callbacks: &JsCallbackRelease,
) -> napi::Result<Option<CodeSplittingMode>> {
  // Reconcile the two still-separate binding inputs — `inlineDynamicImports` and the
  // grouping config (`manualCodeSplitting`, fed from JS `advancedChunks` / `manualChunks`)
  // — into the core's single `codeSplitting` option, whose object form (`Advanced`)
  // carries the groups.
  let manual_code_splitting = manual_code_splitting
    .map(|inner| -> napi::Result<ManualCodeSplittingOptions> {
      Ok(ManualCodeSplittingOptions {
        internal_invalidate_module_info_cache: normalize_invalidate_js_side_cache_option(
          inner.internal_invalidate_module_info_cache,
          "internalInvalidateModuleInfoCache callback",
          callbacks,
        ),
        min_size: inner.min_size,
        min_share_count: inner.min_share_count,
        min_module_size: inner.min_module_size,
        max_module_size: inner.max_module_size,
        max_size: inner.max_size,
        groups: inner
          .groups
          .map(|inner| {
            inner
              .into_iter()
              .map(|item| -> napi::Result<MatchGroup> {
                Ok(MatchGroup {
                  name: match item.name {
                    Either::A(name) => MatchGroupName::Static(name),
                    Either::B(func) => {
                      let func = callbacks.track(func);
                      MatchGroupName::Dynamic(Arc::new(move |module_ids, ctx| {
                        let func = func.clone();
                        let owned_ctx = ctx.clone();
                        Box::pin(async move {
                          func
                            .invoke_async(
                              (module_ids, BindingChunkingContext::new(&owned_ctx)).into(),
                            )
                            .await
                            .context("advancedChunks group name option")
                            .map_err(anyhow::Error::from)
                        })
                      }))
                    }
                  },
                  test: item
                    .test
                    .map(|inner| {
                      normalize_match_group_test(
                        inner,
                        "`manualCodeSplitting` group `test`",
                        "advancedChunks group test option",
                        callbacks,
                      )
                    })
                    .transpose()?,
                  priority: item.priority,
                  min_size: item.min_size,
                  min_share_count: item.min_share_count,
                  max_module_size: item.max_module_size,
                  min_module_size: item.min_module_size,
                  max_size: item.max_size,
                  entries_aware: item.entries_aware,
                  entries_aware_merge_threshold: item.entries_aware_merge_threshold,
                  tags: item.tags.map(|tags| tags.into_iter().map(ModuleTag::from).collect()),
                  include_dependencies_recursively: item.include_dependencies_recursively,
                })
              })
              .collect::<napi::Result<Vec<_>>>()
          })
          .transpose()?,
        include_dependencies_recursively: inner.include_dependencies_recursively,
        experimental_inline_common_chunks: inner
          .experimental_inline_common_chunks
          .map(|inner| -> napi::Result<InlineCommonChunksOptions> {
            Ok(InlineCommonChunksOptions {
              max_size: inner.max_size,
              max_duplicated_size: inner.max_duplicated_size,
              exclude: inner
                .exclude
                .map(|exclude| {
                  exclude
                    .into_iter()
                    .map(|test| {
                      normalize_match_group_test(
                        test,
                        "`codeSplitting.inlineChunks.exclude`",
                        "codeSplitting.inlineChunks.exclude option",
                        callbacks,
                      )
                    })
                    .collect::<napi::Result<Vec<_>>>()
                })
                .transpose()?,
            })
          })
          .transpose()?,
      })
    })
    .transpose()?;
  // `inlineDynamicImports: true` wins and disables splitting. The JS layer already drops
  // (and warns about) any grouping config in this case, so groups normally reach here only
  // when a caller sets the binding fields directly; the `_` drops them to stay consistent.
  Ok(match (inline_dynamic_imports, manual_code_splitting) {
    (Some(true), _) => Some(CodeSplittingMode::Bool(false)),
    (_, Some(groups)) => Some(CodeSplittingMode::Advanced(groups)),
    (Some(false), None) => Some(CodeSplittingMode::Bool(true)),
    (None, None) => None,
  })
}

/// The result of [`normalize_binding_options`].
pub struct NormalizedBindingOptions {
  pub config: BundlerConfig,
  /// The JS functions of the options. The owner of `config` releases them at the end of its close.
  /// See internal-docs/bundler-data-lifecycle/implementation.md ("JS callback lifetime").
  pub callbacks: JsCallbackRelease,
}

#[expect(clippy::too_many_lines)]
pub fn normalize_binding_options(
  input_options: crate::options::BindingInputOptions,
  output_options: crate::options::BindingOutputOptions,
) -> napi::Result<NormalizedBindingOptions> {
  let cwd = PathBuf::from(input_options.cwd);
  // Each JS function of the options goes through `callbacks.track`.
  let callbacks = JsCallbackRelease::default();

  let external = normalize_external_option(input_options.external, &callbacks);
  let get_plugin_timings =
    normalize_plugin_timings_option(input_options.plugin_timings, &callbacks);
  let sourcemap_ignore_list =
    normalize_sourcemap_ignore_list_option(output_options.sourcemap_ignore_list, &callbacks);
  let sourcemap_path_transform =
    normalize_sourcemap_path_transform_option(output_options.sourcemap_path_transform, &callbacks);
  let invalidate_js_side_cache = normalize_invalidate_js_side_cache_option(
    input_options.invalidate_js_side_cache,
    "invalidateJsSideCache option",
    &callbacks,
  );
  let reset_js_module_options =
    normalize_reset_js_module_options_option(input_options.reset_js_module_options, &callbacks);
  let create_js_module_options =
    normalize_create_js_module_options_option(input_options.create_js_module_options, &callbacks);
  let on_log = normalize_on_log_option(input_options.on_log, &callbacks);

  let mut module_types = None;
  if let Some(raw) = input_options.module_types {
    let mut tmp: FxHashMap<_, _> = FxHashMapExt::with_capacity(raw.len());
    for (k, v) in raw {
      tmp.insert(
        k,
        ModuleType::from_known_str(&v)
          .map_err(|err| napi::Error::new(napi::Status::GenericFailure, err))?,
      );
    }
    module_types = Some(tmp);
  }

  let transform_options = input_options.transform.map(normalize_binding_transform_options);

  let bundler_options = BundlerOptions {
    input: Some(input_options.input.into_iter().map(Into::into).collect()),
    cwd: cwd.into(),
    external,
    treeshake: match input_options.treeshake {
      Some(v) => v
        .into_treeshake_options(&callbacks)
        .map_err(|err| napi::Error::new(napi::Status::GenericFailure, err))?,
      None => rolldown::TreeshakeOptions::Boolean(false),
    },
    resolve: input_options.resolve.map(Into::into),
    platform: input_options
      .platform
      .as_deref()
      .map(Platform::try_from)
      .transpose()
      .map_err(|err| napi::Error::new(napi::Status::GenericFailure, err))?,
    shim_missing_exports: input_options.shim_missing_exports,
    name: output_options.name,
    asset_filenames: normalize_asset_file_names_option(
      output_options.asset_file_names,
      &callbacks,
    )?,
    entry_filenames: normalize_chunk_file_names_option(
      output_options.entry_file_names,
      "entryFileNames option",
      &callbacks,
    )?,
    chunk_filenames: normalize_chunk_file_names_option(
      output_options.chunk_file_names,
      "chunkFileNames option",
      &callbacks,
    )?,
    sanitize_filename: normalize_sanitize_filename(output_options.sanitize_file_name, &callbacks)?,
    dir: output_options.dir,
    file: output_options.file,
    charset: output_options
      .charset
      .map(|charset| {
        Ok(match charset.as_str() {
          "ascii" => OutputCharset::Ascii,
          "utf8" => OutputCharset::Utf8,
          _ => {
            return Err(napi::Error::new(
              napi::Status::InvalidArg,
              format!("Invalid value \"{charset}\" for option \"output.charset\" - valid values are \"ascii\" and \"utf8\"."),
            ));
          }
        })
      })
      .transpose()?,
    sourcemap: output_options.sourcemap.map(Into::into),
    es_module: output_options
      .es_module
      .map(|es_module| match es_module {
        Either::A(v) => Ok(EsModuleFlag::from(v)),
        Either::B(v) => EsModuleFlag::try_from(v).map_err(napi::Error::from_reason),
      })
      .transpose()?,
    banner: normalize_addon_option(output_options.banner, "banner option", &callbacks),
    footer: normalize_addon_option(output_options.footer, "footer option", &callbacks),
    post_banner: normalize_addon_option(
      output_options.post_banner,
      "post_banner option",
      &callbacks,
    ),
    post_footer: normalize_addon_option(
      output_options.post_footer,
      "post_footer option",
      &callbacks,
    ),
    intro: normalize_addon_option(output_options.intro, "intro option", &callbacks),
    outro: normalize_addon_option(output_options.outro, "outro option", &callbacks),
    sourcemap_filenames: normalize_chunk_file_names_option(
      output_options.sourcemap_file_names,
      "sourcemapFileNames option",
      &callbacks,
    )?,
    sourcemap_base_url: output_options
      .sourcemap_base_url
      .map(|maybe_url| {
        Url::parse(&maybe_url)
          .map(|mut url| {
            if !url.path().ends_with('/') {
              url.set_path(&rolldown_utils::concat_string!(url.path(), "/"));
            }
            url.to_string()
          })
          .map_err(|_err| {
            napi::Error::new(
              napi::Status::GenericFailure,
              format!(
                "Invalid value for `sourcemapBaseUrl` option, should be a valid URL: {maybe_url}"
              ),
            )
          })
      })
      .transpose()?,
    sourcemap_ignore_list,
    sourcemap_path_transform,
    sourcemap_debug_ids: output_options.sourcemap_debug_ids,
    sourcemap_exclude_sources: output_options.sourcemap_exclude_sources,
    exports: output_options
      .exports
      .map(|format_str| {
        Ok(match format_str.as_str() {
          "auto" => OutputExports::Auto,
          "default" => OutputExports::Default,
          "named" => OutputExports::Named,
          "none" => OutputExports::None,
          _ => {
            return Err(napi::Error::new(
              napi::Status::InvalidArg,
              format!("Invalid value \"{format_str}\" for option \"output.exports\" - valid values are \"auto\", \"default\", \"named\", and \"none\"."),
            ));
          }
        })
      })
      .transpose()?,
    format: output_options
      .format
      .map(|format_str| {
        Ok(match format_str.as_str() {
          "es" => OutputFormat::Esm,
          "cjs" => OutputFormat::Cjs,
          "iife" => OutputFormat::Iife,
          "umd" => OutputFormat::Umd,
          _ => {
            return Err(napi::Error::new(
              napi::Status::InvalidArg,
              format!("Invalid value \"{format_str}\" for option \"output.format\" - valid values are \"es\", \"cjs\", \"iife\", and \"umd\"."),
            ));
          }
        })
      })
      .transpose()?,
    hash_characters: output_options
      .hash_characters
      .map(|format_str| {
        Ok(match format_str.as_str() {
          "base64" => HashCharacters::Base64,
          "base36" => HashCharacters::Base36,
          "hex" => HashCharacters::Hex,
          _ => {
            return Err(napi::Error::new(
              napi::Status::InvalidArg,
              format!("Invalid value \"{format_str}\" for option \"output.hashCharacters\" - valid values are \"base64\", \"base36\", and \"hex\"."),
            ));
          }
        })
      })
      .transpose()?,
    globals: normalize_globals_option(output_options.globals, &callbacks),
    paths: normalize_paths_option(output_options.paths, &callbacks),
    generated_code: output_options
      .generated_code
      .map(normalize_generated_code_option)
      .transpose()?,
    module_types,
    experimental: if let Some(experimental) = input_options.experimental {
      Some(experimental.try_into()?)
    } else {
      None
    },
    minify: output_options
      .minify
      .map(|opts| match opts {
        napi::bindgen_prelude::Either3::A(opts) => Ok(opts.into()),
        napi::bindgen_prelude::Either3::B(opts) => {
          if opts == "dce-only" {
            Ok(RawMinifyOptions::DeadCodeEliminationOnly)
          } else {
            Err(napi::Error::new(napi::Status::InvalidArg, "Invalid minify option"))
          }
        }
        napi::bindgen_prelude::Either3::C(opts) => {
          let oxc_minify_napi::MinifyOptions {
            compress,
            mangle,
            mangle_props,
            codegen,
            // Derived from `output.format` and `output.sourcemap`.
            module: _,
            sourcemap: _,
          } = opts;
          let mangle_properties = mangle_props
            .map(|options| -> Result<RawManglePropertiesOptions, String> {
              let compiled = oxc::minifier::ManglePropertiesOptions::try_from(&options)?;
              let patterns = ManglePropertiesPatterns {
                include: ManglePropertiesPattern {
                  source: options.include.source,
                  flags: options.include.flags,
                },
                exclude: options.exclude.map(|exclude| ManglePropertiesPattern {
                  source: exclude.source,
                  flags: exclude.flags,
                }),
              };
              Ok(RawManglePropertiesOptions { options: compiled, patterns })
            })
            .transpose()
            .map_err(|err| napi::Error::new(napi::Status::InvalidArg, err))?;
          let mangle = match mangle {
            Some(Either::A(false)) => None,
            None | Some(Either::A(true)) => Some(RawMangleOptions::default()),
            Some(Either::B(oxc_minify_napi::MangleOptions {
              toplevel,
              keep_names,
              reserved,
              debug,
            })) => Some(RawMangleOptions {
              top_level: toplevel,
              keep_names: keep_names.map(|keep_names| match keep_names {
                Either::A(false) => oxc::mangler::MangleOptionsKeepNames::all_false(),
                Either::A(true) => oxc::mangler::MangleOptionsKeepNames::all_true(),
                Either::B(keep_names) => oxc::mangler::MangleOptionsKeepNames::from(&keep_names),
              }),
              reserved: reserved.map(|names| names.into_iter().map(Into::into).collect()),
              debug,
            }),
          };
          let compress = match compress {
            Some(Either::A(false)) => None,
            None | Some(Either::A(true)) => Some(RawCompressOptions::default()),
            Some(Either::B(o)) => Some(
              napi_compress_options_to_raw_compress_options(o)
                .map_err(|err| napi::Error::new(napi::Status::InvalidArg, err))?,
            ),
          };
          let (remove_whitespace, ascii_only, legal_comments) = match codegen {
            None => (true, false, None),
            Some(Either::A(remove_whitespace)) => (remove_whitespace, false, None),
            Some(Either::B(oxc_minify_napi::CodegenOptions {
              remove_whitespace,
              ascii_only,
              legal_comments,
            })) => (
              remove_whitespace.unwrap_or(true),
              ascii_only.unwrap_or(false),
              legal_comments.map(|legal| match legal {
                Either::A(LegalCommentsMode::None) => LegalComment::None,
                Either::A(LegalCommentsMode::Inline) => LegalComment::Inline,
                Either::A(LegalCommentsMode::Eof) => LegalComment::Eof,
                Either::A(LegalCommentsMode::External) => LegalComment::External,
                Either::B(linked) => LegalComment::Linked(linked.linked),
              }),
            ),
          };
          Ok(RawMinifyOptions::Object(Box::new(RawMinifyOptionsDetailed {
            mangle,
            mangle_properties: mangle_properties.map(Box::new),
            compress,
            remove_whitespace,
            ascii_only,
            legal_comments,
          })))
        }
      })
      .transpose()?,
    extend: output_options.extend,
    define: input_options.define.map(FxIndexMap::from_iter),
    inject: input_options
      .inject
      .map(|inner| inner.into_iter().map(normalize_binding_inject_import).collect()),
    external_live_bindings: output_options.external_live_bindings,
    code_splitting: normalize_code_splitting(
      output_options.manual_code_splitting,
      output_options.inline_dynamic_imports,
      &callbacks,
    )?,
    dynamic_import_in_cjs: output_options.dynamic_import_in_cjs,
    checks: input_options.checks.map(Into::into),
    profiler_names: input_options.profiler_names,
    watch: input_options.watch.map(|watch| watch.into_watch_option(&callbacks)),
    legal_comments: output_options
      .legal_comments
      .map(|inner| match inner.as_str() {
        "none" => Ok(rolldown::LegalComments::None),
        "inline" => Ok(rolldown::LegalComments::Inline),
        _ => Err(napi::Error::new(
          napi::Status::GenericFailure,
          format!("Invalid value for `legalComments` option: {inner}"),
        )),
      })
      .transpose()?,
    comments: output_options.comments.map(|c| match c {
      napi::Either::A(b) => rolldown::CommentsOptions { legal: b, annotation: b, jsdoc: b },
      napi::Either::B(obj) => rolldown::CommentsOptions {
        legal: obj.legal.unwrap_or(true),
        annotation: obj.annotation.unwrap_or(true),
        jsdoc: obj.jsdoc.unwrap_or(true),
      },
    }),
    drop_labels: input_options.drop_labels,
    keep_names: input_options.keep_names,
    polyfill_require: output_options.polyfill_require,
    plugin_timings: get_plugin_timings,
    transform: transform_options,
    make_absolute_externals_relative: input_options
      .make_absolute_externals_relative
      .map(Into::into),
    devtools: input_options.devtools.map(|inner| rolldown::DevtoolsOptions {
      session_id: inner.session_id,
      mode: inner.mode,
    }),
    invalidate_js_side_cache,
    reset_js_module_options,
    create_js_module_options,
    log_level: Some(input_options.log_level.into()),
    on_log,
    preserve_modules: output_options.preserve_modules,
    virtual_dirname: output_options.virtual_dirname,
    preserve_modules_root: output_options.preserve_modules_root,
    preserve_entry_signatures: input_options
      .preserve_entry_signatures
      .map(std::convert::TryInto::try_into)
      .transpose()?,
    optimization: input_options.optimization.map(OptimizationOption::try_from).transpose()?,
    top_level_var: output_options.top_level_var,
    minify_internal_exports: output_options.minify_internal_exports,
    clean_dir: output_options.clean_dir,
    strict_execution_order: output_options.strict_execution_order,
    strict: output_options
      .strict
      .map(|strict| match strict {
        Either::A(v) => Ok(StrictMode::from(v)),
        Either::B(v) => {
          StrictMode::try_from(v)
            .map_err(napi::Error::from_reason)
        }
      })
      .transpose()?,
    context: input_options.context,
    tsconfig: input_options.tsconfig.map(|v| match v {
      Either::A(v) => TsConfig::Auto(v),
      Either::B(s) => TsConfig::Manual(s.into()),
    })
  };

  let plugins: Vec<SharedPluginable> = input_options
    .plugins
    .into_iter()
    .chain(output_options.plugins)
    .map(|plugin| match plugin {
      Either::A(plugin_options) => JsPlugin::new_shared(plugin_options),
      Either::B(builtin) => {
        // Needs to save the name, since `try_into` will consume the ownership
        let name = format!("{:?}", builtin.__name);
        builtin.try_into().map_err(|err| {
          napi::Error::new(
            napi::Status::InvalidArg,
            format!("Failed to convert builtin plugin '{name}': {err}"),
          )
        })
      }
    })
    .collect::<Result<Vec<_>, _>>()?;

  Ok(NormalizedBindingOptions { config: BundlerConfig::new(bundler_options, plugins), callbacks })
}
