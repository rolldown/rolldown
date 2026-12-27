use std::{
  borrow::Cow,
  env,
  future::Future,
  path::{Path, PathBuf},
  pin::Pin,
  sync::Arc,
};

use anyhow::anyhow;
use arcstr::ArcStr;
use derive_more::Debug;
use owo_colors::OwoColorize;
use rustc_hash::FxHashSet;
use sugar_path::SugarPath;

use rolldown_common::{ImportKind, WatcherChangeKind, side_effects::HookSideEffects};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookUsage, Plugin, PluginContext, PluginHookMeta, typedmap::TypedMapKey,
};
use rolldown_std_utils::PathExt as _;
use rolldown_utils::{
  dataurl::is_data_url, ecmascript::to_ecma_string_literal, pattern_filter::StringOrRegex,
};

use crate::{
  ResolveOptionsExternal,
  builtin::{BuiltinChecker, is_node_like_builtin},
  external::{self, ExternalDecider, ExternalDeciderOptions},
  file_url::file_url_str_to_path_and_postfix,
  resolver::{self, AdditionalOptions, Resolvers},
  utils::{
    BROWSER_EXTERNAL_ID, OPTIONAL_PEER_DEP_ID, is_bare_import, is_windows_drive_path,
    normalize_leading_slashes, normalize_path,
  },
};

const FS_PREFIX: &str = "/@fs/";
const CJS_EXTERNAL_BUILTIN_FACADE_PREFIX: &str = "\0vite:esm-external-builtin-require:";

#[derive(Debug)]
pub struct ViteResolveOptions {
  pub resolve_options: ViteResolveResolveOptions,
  pub tsconfig: Option<String>,
  pub environment_consumer: String,
  pub environment_name: String,
  pub convert_external_require: bool,
  pub builtins: Vec<StringOrRegex>,
  pub external: external::ResolveOptionsExternal,
  pub no_external: external::ResolveOptionsNoExternal,
  pub dedupe: Vec<String>,
  pub disable_cache: bool,
  pub legacy_inconsistent_cjs_interop: bool,
  #[debug(skip)]
  pub finalize_bare_specifier: Option<Arc<FinalizeBareSpecifierCallback>>,
  #[debug(skip)]
  pub finalize_other_specifiers: Option<Arc<FinalizeOtherSpecifiersCallback>>,
  #[debug(skip)]
  pub resolve_subpath_imports: Arc<ResolveSubpathImportsCallback>,

  #[debug(skip)]
  pub on_warn: Option<Arc<OnLogCallback>>,
  #[debug(skip)]
  pub on_debug: Option<Arc<OnLogCallback>>,

  pub yarn_pnp: bool,
}

pub type FinalizeBareSpecifierCallback = dyn (Fn(
    &str,
    &str,
    Option<&str>,
  ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + Sync>>)
  + Send
  + Sync;

pub type FinalizeOtherSpecifiersCallback = dyn (Fn(&str, &str) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + Sync>>)
  + Send
  + Sync;

pub type ResolveSubpathImportsCallback = dyn (Fn(
    &str,
    Option<&str>,
    bool,
    bool,
  ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + Sync>>)
  + Send
  + Sync;

pub type OnLogCallback =
  dyn (Fn(String) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + Sync>>) + Send + Sync;

#[derive(Debug)]
pub struct ViteResolveResolveOptions {
  pub is_build: bool,
  /// Rolldown bundles this environment's output: true in build and in bundled dev.
  pub is_bundled: bool,
  pub is_production: bool,
  pub as_src: bool,
  pub prefer_relative: bool,
  pub is_require: Option<bool>,
  pub root: String,
  pub scan: bool,

  pub main_fields: Vec<String>,
  pub conditions: Vec<String>,
  pub external_conditions: Vec<String>,
  pub extensions: Vec<String>,
  pub try_index: bool,
  pub try_prefix: Option<String>,
  pub preserve_symlinks: bool,
  pub tsconfig_paths: bool,
}

#[derive(Hash, PartialEq, Eq)]
pub struct ResolveIdOptionsScan;

impl TypedMapKey for ResolveIdOptionsScan {
  type Value = bool;
}

#[derive(Debug)]
pub struct ViteResolvePlugin {
  resolve_options: ViteResolveResolveOptions,
  external: external::ResolveOptionsExternal,
  no_external: Arc<external::ResolveOptionsNoExternal>,
  dedupe: Arc<FxHashSet<String>>,
  disable_cache: bool,
  legacy_inconsistent_cjs_interop: bool,
  environment_consumer: String,
  environment_name: String,
  convert_external_require: bool,
  #[debug(skip)]
  finalize_bare_specifier: Option<Arc<FinalizeBareSpecifierCallback>>,
  #[debug(skip)]
  finalize_other_specifiers: Option<Arc<FinalizeOtherSpecifiersCallback>>,
  #[debug(skip)]
  resolve_subpath_imports: Arc<ResolveSubpathImportsCallback>,

  #[debug(skip)]
  on_warn: Option<Arc<OnLogCallback>>,
  #[debug(skip)]
  on_debug: Option<Arc<OnLogCallback>>,

  resolvers: Resolvers,
  external_decider: ExternalDecider,
  builtin_checker: Arc<BuiltinChecker>,
}

impl ViteResolvePlugin {
  pub fn new(options: ViteResolveOptions) -> Self {
    let base_options = resolver::BaseOptions {
      main_fields: &options.resolve_options.main_fields,
      conditions: &options.resolve_options.conditions,
      extensions: &options.resolve_options.extensions,
      is_production: options.resolve_options.is_production,
      try_index: options.resolve_options.try_index,
      try_prefix: &options.resolve_options.try_prefix,
      as_src: options.resolve_options.as_src,
      root: PathBuf::from(&options.resolve_options.root),
      preserve_symlinks: options.resolve_options.preserve_symlinks,
      tsconfig_paths: options.resolve_options.tsconfig_paths,
      tsconfig: options.tsconfig.map(PathBuf::from),
      yarn_pnp: options.yarn_pnp,
    };
    let builtin_checker = Arc::new(BuiltinChecker::new(options.builtins));
    let resolvers = Resolvers::new(
      &base_options,
      &options.resolve_options.external_conditions,
      Arc::clone(&builtin_checker),
    );
    let no_external = Arc::new(options.no_external);
    let dedupe = Arc::new(options.dedupe.into_iter().collect());

    Self {
      external: options.external.clone(),
      no_external: Arc::clone(&no_external),
      dedupe: Arc::clone(&dedupe),
      disable_cache: options.disable_cache,
      legacy_inconsistent_cjs_interop: options.legacy_inconsistent_cjs_interop,
      environment_consumer: options.environment_consumer,
      environment_name: options.environment_name,
      convert_external_require: options.convert_external_require,
      finalize_bare_specifier: options.finalize_bare_specifier,
      finalize_other_specifiers: options.finalize_other_specifiers,
      resolve_subpath_imports: options.resolve_subpath_imports,

      on_warn: options.on_warn,
      on_debug: options.on_debug,

      external_decider: ExternalDecider::new(
        ExternalDeciderOptions {
          external: options.external,
          no_external: Arc::clone(&no_external),
          dedupe,
          legacy_inconsistent_cjs_interop: options.legacy_inconsistent_cjs_interop,
          is_build: options.resolve_options.is_build,
        },
        resolvers.get_for_external(),
        Arc::clone(&builtin_checker),
      ),
      builtin_checker,

      resolvers,
      resolve_options: options.resolve_options,
    }
  }

  // These two callbacks return ids that depend on the state of Vite's dependency optimizer, which
  // Rolldown cannot see. Vite passes them only to dev without bundling.
  async fn finalize_bare_specifier(
    &self,
    ctx: &PluginContext,
    resolved_id: &str,
    raw_id: &str,
    importer: Option<&str>,
  ) -> anyhow::Result<Option<String>> {
    let Some(callback) = &self.finalize_bare_specifier else { return Ok(None) };
    ctx.mark_not_cacheable(|| format!("`{}` called `finalizeBareSpecifier`", self.name()));
    callback(resolved_id, raw_id, importer).await
  }

  async fn finalize_other_specifiers(
    &self,
    ctx: &PluginContext,
    resolved_id: &str,
    raw_id: &str,
  ) -> anyhow::Result<Option<String>> {
    let Some(callback) = &self.finalize_other_specifiers else { return Ok(None) };
    ctx.mark_not_cacheable(|| format!("`{}` called `finalizeOtherSpecifiers`", self.name()));
    callback(resolved_id, raw_id).await
  }

  async fn warn(&self, ctx: &PluginContext, message: String) -> anyhow::Result<()> {
    if let Some(on_warn) = &self.on_warn {
      // A saved result can replay `ctx.warn`, but not this callback.
      ctx.mark_not_cacheable(|| format!("`{}` sent a warning to `onWarn`", self.name()));
      on_warn(message).await
    } else {
      ctx.warn(rolldown_common::LogWithoutPlugin { message, ..Default::default() });
      Ok(())
    }
  }

  #[inline]
  async fn debug_log<T: FnOnce() -> String>(
    &self,
    ctx: &PluginContext,
    message: T,
  ) -> anyhow::Result<()> {
    let Some(on_debug) = &self.on_debug else { return Ok(()) };
    // As with `warn`: a saved result cannot send this log to the callback again.
    ctx.mark_not_cacheable(|| format!("`{}` sent a debug log to `onDebug`", self.name()));
    on_debug(message()).await
  }

  fn get_resolver(
    &self,
    args: &HookResolveIdArgs<'_>,
    importer: Option<&str>,
  ) -> &resolver::Resolver {
    let additional_options = AdditionalOptions::new(
      self.resolve_options.is_require.unwrap_or(args.kind == ImportKind::Require),
      self.resolve_options.prefer_relative
        || args.is_entry
        || importer.is_some_and(|i| i.ends_with(".html")),
    );
    self.resolvers.get(additional_options)
  }

  async fn resolve_glob_tsconfig_path_alias(
    &self,
    ctx: &PluginContext,
    resolver: &resolver::Resolver,
    importer: &str,
    id: &str,
    specifier: &str,
    paths_only: bool,
  ) -> HookResolveIdReturn {
    let mut candidates = resolver.resolve_tsconfig_path_alias(importer, specifier, paths_only)?;
    if candidates.len() > 1 {
      self
        .warn(
          ctx,
          format!(
            "The glob \"{specifier}\" matches a tsconfig `paths` entry with multiple targets. \
             Currently, multiple target `paths` is not supported for glob resolution. The first (\"{}\") is used unconditionally.",
            candidates[0]
          ),
        )
        .await?;
    }
    if !candidates.is_empty() {
      let mapped = candidates.swap_remove(0);
      self
        .debug_log(ctx, || format!("[glob-tsconfig-paths] {} -> {}", id.cyan(), mapped.dimmed()))
        .await?;
      return Ok(Some(HookResolveIdOutput { id: mapped.into(), ..Default::default() }));
    }
    Ok(None)
  }

  fn resolve_builtin_for_server(
    &self,
    args: &HookResolveIdArgs<'_>,
    id: &str,
  ) -> HookResolveIdOutput {
    // Convert CommonJS requires of Node built-ins to ESM imports for webworker SSR builds.
    if self.convert_external_require && args.kind == ImportKind::Require && is_node_like_builtin(id)
    {
      return HookResolveIdOutput {
        id: format!("{CJS_EXTERNAL_BUILTIN_FACADE_PREFIX}{id}").into(),
        ..Default::default()
      };
    }

    HookResolveIdOutput {
      id: id.into(),
      external: Some(true.into()),
      side_effects: Some(HookSideEffects::False),
      ..Default::default()
    }
  }
}

impl Plugin for ViteResolvePlugin {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("rolldown:vite-resolve")
  }

  async fn resolve_id(
    &self,
    ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    let scan =
      args.custom.get(&ResolveIdOptionsScan).is_some_and(|v| *v) || self.resolve_options.scan;
    let importer = args.importer_raw_id.or(args.importer);

    if args.specifier.starts_with('\0')
      || args.specifier.starts_with("virtual:")
      // When injected directly in html/client code
      || args.specifier.starts_with("/virtual:")
    {
      return Ok(None);
    }

    if args
      .importer
      .is_some_and(|importer| importer.starts_with(CJS_EXTERNAL_BUILTIN_FACADE_PREFIX))
    {
      return Ok(Some(HookResolveIdOutput {
        id: args.specifier.into(),
        external: Some(true.into()),
        side_effects: Some(HookSideEffects::False), // because it is always a built-in module
        ..Default::default()
      }));
    }

    if args.specifier.starts_with(BROWSER_EXTERNAL_ID) {
      return Ok(Some(HookResolveIdOutput { id: args.specifier.into(), ..Default::default() }));
    }

    if self.disable_cache {
      self.resolvers.clear_cache();
    }

    let mut id = {
      #[cfg(windows)]
      {
        // handle /C:/foo/bar
        args
          .specifier
          .strip_prefix('/')
          .filter(|p| is_windows_drive_path(p))
          .map_or(Cow::Borrowed(args.specifier), Cow::Borrowed)
      }
      #[cfg(not(windows))]
      {
        Cow::Borrowed(args.specifier)
      }
    };

    if args.specifier.starts_with('#') {
      if self.resolve_options.tsconfig_paths {
        let resolver = self.get_resolver(args, importer);

        // `tsconfig.json` `paths` takes precedence over `package.json` `imports`
        // (matching TypeScript and oxc-resolver).
        if args.custom.get(&rolldown_plugin_utils::constants::ViteImportGlob).is_some() {
          if let Some(importer) = importer
            && let Some(mapped) =
              self.resolve_glob_tsconfig_path_alias(ctx, resolver, importer, &id, &id, true).await?
          {
            return Ok(Some(mapped));
          }
        } else if let Some(mut resolved) = resolver.normalize_oxc_resolver_result(
          &id,
          importer,
          &self.dedupe,
          self.legacy_inconsistent_cjs_interop,
          &resolver.resolve_raw_without_imports(&id, importer),
        )? {
          if !scan
            && let Some(finalized) = self.finalize_other_specifiers(ctx, &resolved.id, &id).await?
          {
            resolved.id = finalized.into();
          }
          self
            .debug_log(ctx, || format!("[other] {} -> {}", id.cyan(), resolved.id.dimmed()))
            .await?;
          return Ok(Some(resolved));
        }
      }

      if let Some(resolved_imports) =
        (self.resolve_subpath_imports)(&id, importer, args.kind == ImportKind::Require, scan)
          .await?
      {
        id = Cow::Owned(resolved_imports);
        if args
          .custom
          .get(&rolldown_plugin_utils::constants::ViteImportGlob)
          .is_some_and(|v| v.is_sub_imports_pattern())
        {
          let base_dir = importer
            .and_then(|importer| Path::new(importer).parent())
            .unwrap_or(Path::new(&self.resolve_options.root));
          let joined = base_dir.join(id.as_ref());
          let path = joined.normalize();
          let package_json_path = (!self.legacy_inconsistent_cjs_interop)
            .then(|| {
              self
                .resolvers
                .get_nearest_package_json(path.to_str().unwrap())
                .map(|pj| pj.realpath().to_str().unwrap().to_string())
            })
            .flatten();
          return Ok(Some(HookResolveIdOutput {
            id: ArcStr::from(path.to_slash()),
            package_json_path,
            ..Default::default()
          }));
        }
      }
    }

    // explicit fs paths that starts with /@fs/*
    if self.resolve_options.as_src && id.starts_with(FS_PREFIX) {
      let mut res = fs_path_from_id(&id);
      // We don't need to resolve these paths since they are already resolved
      // always return here even if res doesn't exist since /@fs/ is explicit
      // if the file doesn't exist it should be a 404.
      if let Some(finalized) = self.finalize_other_specifiers(ctx, &res, &id).await? {
        res = finalized.into();
      }
      self.debug_log(ctx, || format!("[@fs] {} -> {}", id.cyan(), res.dimmed())).await?;
      return Ok(Some(HookResolveIdOutput { id: res.into(), ..Default::default() }));
    }

    // file url as path
    if id.starts_with("file://") {
      let (path, postfix) = file_url_str_to_path_and_postfix(&id)?;
      let mut res = normalize_path(&path).into_owned() + &postfix;
      if let Some(finalized) = self.finalize_other_specifiers(ctx, &res, &id).await? {
        res = finalized;
      }
      let package_json_path = (!self.legacy_inconsistent_cjs_interop)
        .then(|| {
          self
            .resolvers
            .get_nearest_package_json(&path)
            .map(|pj| pj.realpath().to_str().unwrap().to_string())
        })
        .flatten();
      return Ok(Some(HookResolveIdOutput {
        id: res.into(),
        package_json_path,
        ..Default::default()
      }));
    }

    // data uri: pass through (this only happens during build and will be handled by rolldown)
    if is_data_url(&id) {
      return Ok(None);
    }

    let resolver = self.get_resolver(args, importer);

    let specifier = normalize_leading_slashes(&id);

    // tsconfig `paths` mapping for `import.meta.glob`.
    // The specifier is a glob pattern so we need to apply the mapping here,
    // otherwise the mapping will be ignored as the mapped path does not point at a
    // real file.
    if self.resolve_options.tsconfig_paths
      && args.custom.get(&rolldown_plugin_utils::constants::ViteImportGlob).is_some()
      && let Some(importer) = importer
      && let Some(mapped) = self
        .resolve_glob_tsconfig_path_alias(ctx, resolver, importer, &id, specifier, false)
        .await?
    {
      return Ok(Some(mapped));
    }

    if is_bare_import(&id) {
      let external = self.resolve_options.is_build
        && self.environment_consumer == "server"
        && self.external_decider.is_external(&id, importer);
      let result = resolver.resolve_bare_import(
        &id,
        importer,
        external,
        &self.dedupe,
        self.legacy_inconsistent_cjs_interop,
      )?;
      if let Some(mut result) = result {
        if self.environment_consumer == "server"
          && self.convert_external_require
          && args.kind == ImportKind::Require
          && is_node_like_builtin(&id)
          && result.external.as_ref().is_some_and(|external| external.is_external())
        {
          return Ok(Some(self.resolve_builtin_for_server(args, &id)));
        }

        if !scan && result.id.as_path().is_in_node_modules() {
          // dependency optimizer only tracks plain entries. Finalize attributed imports
          // like direct source URLs so both paths receive the same version query.
          let finalized = if args.attributes.is_empty() {
            self.finalize_bare_specifier(ctx, &result.id, &id, importer).await?
          } else {
            self.finalize_other_specifiers(ctx, &result.id, &id).await?
          };
          if let Some(finalized) = finalized {
            result.id = finalized.into();
          }
        }

        self.debug_log(ctx, || format!("[bare] {} -> {}", id.cyan(), result.id.dimmed())).await?;
        return Ok(Some(result));
      }

      // built-ins
      // externalize if building for a server environment, otherwise redirect to an empty module
      if self.environment_consumer == "server" && self.builtin_checker.is_builtin(&id) {
        return Ok(Some(self.resolve_builtin_for_server(args, &id)));
      } else if self.environment_consumer == "server" && is_node_like_builtin(&id) {
        if !(matches!(self.external, ResolveOptionsExternal::True)
          || self.external.is_external_explicitly(&id))
        {
          let mut message = format!("Automatically externalized node built-in module \"{}\"", id);
          if let Some(importer) = args.importer {
            let current_dir =
              env::current_dir().unwrap_or(PathBuf::from(&self.resolve_options.root));
            message.push_str(&format!(
              " imported from \"{}\"",
              Path::new(importer).relative(current_dir).to_string_lossy()
            ));
          }
          message.push_str(&format!(
            ". Consider adding it to environments.{}.external if it is intended.",
            self.environment_name
          ));
          self.warn(ctx, message).await?;
        }

        return Ok(Some(self.resolve_builtin_for_server(args, &id)));
      } else if self.environment_consumer == "client" && is_node_like_builtin(&id) {
        if self.no_external.is_true()
            // if both noExternal and external are true, noExternal will take the higher priority and bundle it.
            // only if the id is explicitly listed in external, we will externalize it and skip this error.
            &&(matches!(self.external, ResolveOptionsExternal::True)
            || !self.external.is_external_explicitly(&id))
        {
          let mut message = format!("Cannot bundle Node.js built-in \"{id}\"");
          if let Some(importer) = args.importer {
            let current_dir =
              env::current_dir().unwrap_or(PathBuf::from(&self.resolve_options.root));
            message.push_str(&format!(
              " imported from \"{}\"",
              Path::new(importer).relative(current_dir).to_string_lossy()
            ));
          }
          message.push_str(&format!(
            ". Consider disabling environments.{}.noExternal or remove the built-in dependency.",
            self.environment_name
          ));
          return Err(anyhow!(message));
        }

        if !self.resolve_options.as_src {
          self
            .debug_log(ctx, || {
              let mut message = format!("externalized node built-in \"{id}\" to empty module.");
              if let Some(importer) = args.importer {
                message.push_str(&format!(" (imported by: {})", importer.dimmed().white()));
              }
              message
            })
            .await?;
        } else if self.resolve_options.is_production {
          let mut message =
            format!("Module \"{id}\" has been externalized for browser compatibility");
          if let Some(importer) = args.importer {
            message.push_str(&format!(", imported by \"{importer}\"",));
          }
          message.push_str(
              ". See https://vite.dev/guide/troubleshooting.html#module-externalized-for-browser-compatibility for more details."
          );
          self.warn(ctx, message).await?;
        }
        return Ok(Some(HookResolveIdOutput {
          id: if self.resolve_options.is_production {
            arcstr::literal!(BROWSER_EXTERNAL_ID)
          } else {
            format!("{BROWSER_EXTERNAL_ID}:{id}").into()
          },
          ..Default::default()
        }));
      }
    }

    let resolved = resolver.normalize_oxc_resolver_result(
      specifier,
      importer,
      &self.dedupe,
      self.legacy_inconsistent_cjs_interop,
      &resolver.resolve_raw(specifier, importer, false),
    )?;
    if let Some(mut resolved) = resolved {
      if !scan
        && let Some(finalized) = self.finalize_other_specifiers(ctx, &resolved.id, &id).await?
      {
        resolved.id = finalized.into();
      }
      self.debug_log(ctx, || format!("[other] {} -> {}", id.cyan(), resolved.id.dimmed())).await?;
      return Ok(Some(resolved));
    }

    // `//something` may resolve to a file so this check should be done after file checks
    if is_external_url(&id) {
      return Ok(Some(HookResolveIdOutput {
        id: id.into(),
        external: Some(true.into()),
        ..Default::default()
      }));
    }

    self.debug_log(ctx, || format!("[fallthrough] {}", id.dimmed())).await?;
    Ok(None)
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn load(
    &self,
    _ctx: rolldown_plugin::SharedLoadPluginContext,
    args: &HookLoadArgs<'_>,
  ) -> HookLoadReturn {
    if let Some(module_id) = args.id.strip_prefix(CJS_EXTERNAL_BUILTIN_FACADE_PREFIX) {
      let module_id_literal = serde_json::to_string(module_id)?;
      let value = if nodejs_built_in_modules::is_nodejs_builtin_module(module_id) {
        "m.default"
      } else {
        "Object.prototype.hasOwnProperty.call(m, 'module.exports') ? m['module.exports'] : { ...m }"
      };
      return Ok(Some(HookLoadOutput {
        code: format!("import * as m from {module_id_literal};module.exports = {value};").into(),
        ..Default::default()
      }));
    }

    if let Some(id_without_prefix) = args.id.strip_prefix(BROWSER_EXTERNAL_ID) {
      // A bare `__vite-browser-external` (no `:name` suffix) is a `browser` field `false`
      // mapping. Per the browser field spec it must resolve to an empty module, not the proxy
      // that throws on property access.
      let is_browser_field_false = id_without_prefix.is_empty();

      if self.resolve_options.is_bundled {
        if self.resolve_options.is_production || is_browser_field_false {
          // rolldown treats missing export as an error, and will break the bundle.
          // So use cjs to avoid it.
          return Ok(Some(HookLoadOutput {
            code: arcstr::literal!("module.exports = {}"),
            ..Default::default()
          }));
        } else {
          return Ok(Some(HookLoadOutput {
            // trim leading `:`
            code: get_development_build_browser_external_module_code(&id_without_prefix[1..]),
            ..Default::default()
          }));
        }
      } else if self.resolve_options.is_production || is_browser_field_false {
        // unbundled dev serves this module as is, so it needs to be esm
        return Ok(Some(HookLoadOutput {
          code: arcstr::literal!("export default {}"),
          ..Default::default()
        }));
      } else {
        return Ok(Some(HookLoadOutput {
          // trim leading `:`
          code: get_development_dev_browser_external_module_code(&id_without_prefix[1..]),
          ..Default::default()
        }));
      }
    }

    if args.id.starts_with(OPTIONAL_PEER_DEP_ID) {
      let [_, peer_dep, parent_dep] = args.id.splitn(3, ":").collect::<Vec<&str>>()[..] else {
        unreachable!()
      };

      return Ok(Some(HookLoadOutput {
        code: get_optional_peer_dep_module_code(
          peer_dep,
          parent_dep,
          self.resolve_options.is_production,
        ),
        ..Default::default()
      }));
    }

    Ok(None)
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn watch_change(
    &self,
    _ctx: &PluginContext,
    _path: &str,
    _event: WatcherChangeKind,
  ) -> rolldown_plugin::HookNoopReturn {
    self.resolvers.clear_cache();
    Ok(())
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load | HookUsage::WatchChange
  }
}

// rolldown uses esbuild interop helper, so copy the proxy module from https://github.com/vitejs/vite/blob/main/packages/vite/src/node/optimizer/esbuildDepPlugin.ts#L259
fn get_development_build_browser_external_module_code(id_without_prefix: &str) -> ArcStr {
  let path = to_ecma_string_literal(id_without_prefix, false);
  arcstr::format!(
    "\
module.exports = Object.create(new Proxy({{}}, {{
  get(_, key) {{
    if (
      key !== '__esModule' &&
      key !== '__proto__' &&
      key !== 'constructor' &&
      key !== 'splice'
    ) {{
      const path = {path};
      throw new Error(`Module \"${{path}}\" has been externalized for browser compatibility. Cannot access \"${{path}}.${{key}}\" in client code.  See https://vite.dev/guide/troubleshooting.html#module-externalized-for-browser-compatibility for more details.`)
    }}
  }}
}}))\
    "
  )
}
fn get_development_dev_browser_external_module_code(id_without_prefix: &str) -> ArcStr {
  let path = to_ecma_string_literal(id_without_prefix, false);
  arcstr::format!(
    "\
export default new Proxy({{}}, {{
  get(_, key) {{
    const path = {path};
    throw new Error(`Module \"${{path}}\" has been externalized for browser compatibility. Cannot access \"${{path}}.${{key}}\" in client code.  See https://vite.dev/guide/troubleshooting.html#module-externalized-for-browser-compatibility for more details.`)
  }}
}})\
    "
  )
}
fn get_optional_peer_dep_module_code(
  peer_dep: &str,
  parent_dep: &str,
  is_production: bool,
) -> ArcStr {
  let additional_message = if is_production { " Is it installed?" } else { "" };
  let peer_dep = to_ecma_string_literal(peer_dep, false);
  let parent_dep = to_ecma_string_literal(parent_dep, false);
  arcstr::format!(
    "\
export default {{}};
const peerDep = {peer_dep};
const parentDep = {parent_dep};
throw new Error(`Could not resolve \"${{peerDep}}\" imported by \"${{parentDep}}\".{additional_message}`)\
    "
  )
}

fn fs_path_from_id(id: &str) -> Cow<'_, str> {
  let fs_path = normalize_path(id.strip_prefix(FS_PREFIX).unwrap_or(id));
  if fs_path.starts_with('/') || is_windows_drive_path(&fs_path) {
    return fs_path;
  }
  format!("/{fs_path}").into()
}

fn is_external_url(id: &str) -> bool {
  if let Some(double_slash_pos) = id.find("//") {
    if double_slash_pos == 0 {
      true
    } else {
      let protocol = &id[0..double_slash_pos];
      protocol.strip_suffix(':').map(|p| p.bytes().all(|c| c.is_ascii_alphabetic())).is_some()
    }
  } else {
    false
  }
}

#[cfg(test)]
mod tests {
  use std::{
    fs,
    path::Path,
    sync::{
      Arc,
      atomic::{AtomicUsize, Ordering},
    },
  };

  use rolldown_common::{ImportAttributes, ImportKind};
  use rolldown_plugin::{CustomField, HookResolveIdArgs, Plugin, PluginContext};
  use rolldown_plugin_utils::constants::{ViteImportGlob, ViteImportGlobValue};
  use tempfile::tempdir;

  use super::{
    FinalizeOtherSpecifiersCallback, ResolveIdOptionsScan, ResolveSubpathImportsCallback,
    ViteResolveOptions, ViteResolvePlugin, ViteResolveResolveOptions,
  };
  use crate::{ResolveOptionsExternal, ResolveOptionsNoExternal, utils::normalize_path};

  fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
      fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
  }

  fn create_plugin(
    root: &Path,
    tsconfig_paths: bool,
    tsconfig: Option<String>,
    resolve_subpath_imports: Arc<ResolveSubpathImportsCallback>,
    finalize_other_specifiers: Option<Arc<FinalizeOtherSpecifiersCallback>>,
    environment_consumer: &str,
    external: ResolveOptionsExternal,
  ) -> ViteResolvePlugin {
    ViteResolvePlugin::new(ViteResolveOptions {
      resolve_options: ViteResolveResolveOptions {
        is_build: true,
        is_bundled: true,
        is_production: false,
        as_src: false,
        prefer_relative: false,
        is_require: None,
        root: root.to_str().unwrap().to_string(),
        scan: false,
        main_fields: vec!["module".into(), "main".into()],
        conditions: vec!["import".into(), "default".into()],
        external_conditions: vec!["node".into()],
        extensions: [".mjs", ".js", ".mts", ".ts", ".jsx", ".tsx", ".json"]
          .map(String::from)
          .into(),
        try_index: true,
        try_prefix: None,
        preserve_symlinks: false,
        tsconfig_paths,
      },
      tsconfig,
      environment_consumer: environment_consumer.into(),
      environment_name: if environment_consumer == "server" { "ssr" } else { "client" }.into(),
      convert_external_require: false,
      builtins: vec![],
      external,
      no_external: ResolveOptionsNoExternal::new_vec(vec![]),
      dedupe: vec![],
      disable_cache: false,
      legacy_inconsistent_cjs_interop: false,
      finalize_bare_specifier: None,
      finalize_other_specifiers,
      resolve_subpath_imports,
      on_warn: None,
      on_debug: None,
      yarn_pnp: false,
    })
  }

  async fn resolve(
    plugin: &ViteResolvePlugin,
    specifier: &str,
    importer: Option<&str>,
    custom: CustomField,
  ) -> anyhow::Result<Option<rolldown_plugin::HookResolveIdOutput>> {
    resolve_with_kind(plugin, specifier, importer, ImportKind::Import, custom).await
  }

  async fn resolve_with_kind(
    plugin: &ViteResolvePlugin,
    specifier: &str,
    importer: Option<&str>,
    kind: ImportKind,
    custom: CustomField,
  ) -> anyhow::Result<Option<rolldown_plugin::HookResolveIdOutput>> {
    let ctx = PluginContext::new_napi_context();
    let empty_attrs = ImportAttributes::default();
    plugin
      .resolve_id(
        &ctx,
        &HookResolveIdArgs {
          importer,
          importer_raw_id: None,
          specifier,
          is_entry: false,
          kind,
          custom: Arc::new(custom),
          attributes: &empty_attrs,
          importer_attributes: &empty_attrs,
          importer_source_phase: false,
        },
      )
      .await
  }

  fn subpath_imports_callback(
    root: &Path,
    calls: Arc<AtomicUsize>,
  ) -> Arc<ResolveSubpathImportsCallback> {
    let root = root.to_path_buf();
    Arc::new(move |id, _importer, is_require, _scan| {
      calls.fetch_add(1, Ordering::SeqCst);
      let mapped = if let Some(rest) = id.strip_prefix("#x/") {
        Some(normalize_path(&root.join("shared").join(rest).to_string_lossy()).into_owned())
      } else if let Some(rest) = id.strip_prefix("#only-import/") {
        let dir = if is_require { "shared-cjs" } else { "shared" };
        Some(normalize_path(&root.join(dir).join(rest).to_string_lossy()).into_owned())
      } else if id == "#dep" {
        Some("some-pkg".to_string())
      } else {
        None
      };
      Box::pin(async move { Ok(mapped) })
    })
  }

  #[tokio::test]
  async fn tsconfig_paths_precedes_package_imports_for_hash_specifiers() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_file(
      &root.join("package.json"),
      r##"{ "imports": { "#x/*": "./shared/*", "#only-import/*": "./shared/*" } }"##,
    );
    write_file(
      &root.join("tsconfig.json"),
      r##"{ "compilerOptions": { "paths": { "#x/*": ["./override/*", "./shared/*"] } } }"##,
    );
    let importer = root.join("src/main.ts");
    write_file(&importer, "");
    write_file(&root.join("override/a.ts"), "export const a = 'override';");
    write_file(&root.join("shared/a.ts"), "export const a = 'shared';");
    write_file(&root.join("shared/b.ts"), "export const b = 'shared';");
    write_file(&root.join("override/c.ts"), "export const c = 'override';");
    write_file(&root.join("shared/d.ts"), "export const d = 'shared';");
    write_file(&root.join("shared-cjs/d.ts"), "export const d = 'cjs';");

    let imports_calls = Arc::new(AtomicUsize::new(0));
    let finalize_calls = Arc::new(AtomicUsize::new(0));
    let finalize_calls_clone = Arc::clone(&finalize_calls);
    let finalize_other: Arc<FinalizeOtherSpecifiersCallback> = Arc::new(move |resolved, _raw| {
      finalize_calls_clone.fetch_add(1, Ordering::SeqCst);
      let out = format!("{resolved}?finalized");
      Box::pin(async move { Ok(Some(out)) })
    });

    let plugin = create_plugin(
      &root,
      true,
      None,
      subpath_imports_callback(&root, Arc::clone(&imports_calls)),
      Some(finalize_other),
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );
    let importer_str = importer.to_str().unwrap();

    // `#x/a` exists in both `override/` and `shared/` -> resolves to `override/a.ts`.
    let res = resolve(&plugin, "#x/a", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.ts?finalized"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 0);
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 1);

    // `scan: true` skips `finalize_other_specifiers`.
    let mut scan_custom = CustomField::new();
    scan_custom.insert(ResolveIdOptionsScan, true);
    let res = resolve(&plugin, "#x/a", Some(importer_str), scan_custom).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.ts"), "{res:?}");
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 1);

    // `#x/b` only exists in `shared/` (second `paths` target) -> resolves to `shared/b.ts`.
    let res = resolve(&plugin, "#x/b", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/b.ts?finalized"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 0);

    // `#x/c` only exists in `override/` (absent in `imports` target `./shared/*`) -> resolves to `override/c.ts`.
    let res = resolve(&plugin, "#x/c", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/c.ts?finalized"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 0);

    // `#only-import/d` is not in `paths` -> resolves via `resolve_subpath_imports` preserving conditions.
    let res =
      resolve(&plugin, "#only-import/d", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/d.ts?finalized"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 1);

    // Verify `is_require` condition is still forwarded to `resolve_subpath_imports`.
    let res = resolve_with_kind(
      &plugin,
      "#only-import/d",
      Some(importer_str),
      ImportKind::Require,
      CustomField::new(),
    )
    .await
    .unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared-cjs/d.ts?finalized"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 2);
  }

  #[tokio::test]
  async fn falls_back_to_subpath_imports_when_no_tsconfig_path_target_exists() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_file(
      &root.join("package.json"),
      r##"{ "imports": { "#x/*": "./shared/*", "#dep": "some-pkg" } }"##,
    );
    write_file(
      &root.join("tsconfig.json"),
      r##"{ "compilerOptions": { "paths": { "#x/*": ["./override/*"] } } }"##,
    );
    let importer = root.join("src/main.ts");
    write_file(&importer, "");
    write_file(&root.join("shared/only-in-imports.ts"), "export const x = 1;");
    write_file(
      &root.join("node_modules/some-pkg/package.json"),
      r#"{ "name": "some-pkg", "main": "index.js" }"#,
    );
    write_file(&root.join("node_modules/some-pkg/index.js"), "module.exports = {};");

    let imports_calls = Arc::new(AtomicUsize::new(0));
    let plugin = create_plugin(
      &root,
      true,
      None,
      subpath_imports_callback(&root, Arc::clone(&imports_calls)),
      None,
      "server",
      ResolveOptionsExternal::True,
    );
    let importer_str = importer.to_str().unwrap();

    // `paths` matches `#x/*`, but `override/only-in-imports` does not exist -> falls back to `resolve_subpath_imports`.
    let res =
      resolve(&plugin, "#x/only-in-imports", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/only-in-imports.ts"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 1);

    // `#dep` mapped to a bare specifier via `resolve_subpath_imports` still respects SSR `external`.
    let res = resolve(&plugin, "#dep", Some(importer_str), CustomField::new()).await.unwrap();
    let output = res.unwrap();
    assert_eq!(output.id, "some-pkg");
    assert!(output.external.as_ref().is_some_and(|e| e.is_external()));
    assert_eq!(imports_calls.load(Ordering::SeqCst), 2);
  }

  #[tokio::test]
  async fn tsconfig_paths_disabled_uses_subpath_imports() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_file(&root.join("package.json"), r##"{ "imports": { "#x/*": "./shared/*" } }"##);
    write_file(
      &root.join("tsconfig.json"),
      r##"{ "compilerOptions": { "paths": { "#x/*": ["./override/*", "./shared/*"] } } }"##,
    );
    let importer = root.join("src/main.ts");
    write_file(&importer, "");
    write_file(&root.join("override/a.ts"), "export const a = 'override';");
    write_file(&root.join("shared/a.ts"), "export const a = 'shared';");
    write_file(&root.join("override/c.ts"), "export const c = 'override';");

    let imports_calls = Arc::new(AtomicUsize::new(0));
    let plugin = create_plugin(
      &root,
      false,
      None,
      subpath_imports_callback(&root, Arc::clone(&imports_calls)),
      None,
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );
    let importer_str = importer.to_str().unwrap();

    let res = resolve(&plugin, "#x/a", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/a.ts"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 1);

    // With `tsconfig_paths: false`, `#x/c` is rewritten to `shared/c` which does not exist.
    let res = resolve(&plugin, "#x/c", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.is_none(), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 2);
  }

  #[tokio::test]
  async fn preserves_asset_extensions_and_query_hash_suffixes() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_file(&root.join("package.json"), r##"{ "imports": { "#x/*": "./shared/*" } }"##);
    write_file(
      &root.join("tsconfig.json"),
      r##"{ "compilerOptions": { "paths": { "#x/*": ["./override/*"] } } }"##,
    );
    let importer = root.join("src/main.ts");
    write_file(&importer, "");
    write_file(&root.join("override/a.svg"), "<svg/>");
    write_file(&root.join("override/a.ts"), "export const a = 1;");
    write_file(&root.join("shared/only-in-imports.svg"), "<svg/>");

    let imports_calls = Arc::new(AtomicUsize::new(0));
    let plugin = create_plugin(
      &root,
      true,
      None,
      subpath_imports_callback(&root, Arc::clone(&imports_calls)),
      None,
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );
    let importer_str = importer.to_str().unwrap();

    let res = resolve(&plugin, "#x/a.svg", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.svg"), "{res:?}");

    let res =
      resolve(&plugin, "#x/a.svg?raw", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.svg?raw"), "{res:?}");

    let res =
      resolve(&plugin, "#x/a.svg?url", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.svg?url"), "{res:?}");

    let res = resolve(&plugin, "#x/a?raw", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.ts?raw"), "{res:?}");

    let res =
      resolve(&plugin, "#x/a.svg#icon", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.svg#icon"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 0);

    let res =
      resolve(&plugin, "#x/only-in-imports.svg?raw", Some(importer_str), CustomField::new())
        .await
        .unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/only-in-imports.svg?raw"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 1);
  }

  #[tokio::test]
  async fn handles_importer_edge_cases_and_no_infinite_recursion() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_file(&root.join("package.json"), r##"{ "imports": { "#x/*": "./shared/*" } }"##);
    write_file(
      &root.join("tsconfig.json"),
      r##"{
        "compilerOptions": {
          "paths": {
            "#x/*": ["./override/*"],
            "#loop/*": ["#loop/*"],
            "#bare/*": ["some-pkg/*"],
            "@/*": ["./override/*"]
          }
        }
      }"##,
    );
    let importer = root.join("src/main.ts");
    write_file(&importer, "");
    write_file(&root.join("src/local.ts"), "export const local = 1;");
    write_file(&root.join("override/a.ts"), "export const a = 'override';");
    write_file(&root.join("shared/a.ts"), "export const a = 'shared';");

    let imports_calls = Arc::new(AtomicUsize::new(0));
    let plugin = create_plugin(
      &root,
      true,
      None,
      subpath_imports_callback(&root, Arc::clone(&imports_calls)),
      None,
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );
    let importer_str = importer.to_str().unwrap();

    // Importer with query params still discovers `tsconfig.json`.
    let importer_with_query = format!("{importer_str}?v=123");
    let res =
      resolve(&plugin, "#x/a", Some(&importer_with_query), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.ts"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 0);

    // `importer: None` under auto-discovery falls back to `resolve_subpath_imports`.
    let res = resolve(&plugin, "#x/a", None, CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/a.ts"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 1);

    // Virtual importer falls back to `resolve_subpath_imports`.
    let res = resolve(&plugin, "#x/a", Some("virtual:entry"), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/a.ts"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 2);

    // Self-referential `#loop/*` or bare-looking `#bare/*` in `paths` must not infinitely recurse.
    let res = resolve(&plugin, "#loop/a", Some(importer_str), CustomField::new()).await;
    assert!(matches!(res, Ok(None) | Err(_)), "{res:?}");
    let res = resolve(&plugin, "#bare/a", Some(importer_str), CustomField::new()).await;
    assert!(matches!(res, Ok(None) | Err(_)), "{res:?}");

    // Non-`#` specifiers remain unaffected and never call `resolve_subpath_imports`.
    let before = imports_calls.load(Ordering::SeqCst);
    let res = resolve(&plugin, "@/a", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.ts"), "{res:?}");
    let res = resolve(&plugin, "./local", Some(importer_str), CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/src/local.ts"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), before);

    // With explicit `tsconfig`, even `importer: None` resolves via `paths`.
    let manual_calls = Arc::new(AtomicUsize::new(0));
    let manual_plugin = create_plugin(
      &root,
      true,
      Some(root.join("tsconfig.json").to_str().unwrap().to_string()),
      subpath_imports_callback(&root, Arc::clone(&manual_calls)),
      None,
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );
    let res = resolve(&manual_plugin, "#x/a", None, CustomField::new()).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/a.ts"), "{res:?}");
    assert_eq!(manual_calls.load(Ordering::SeqCst), 0);
  }

  #[tokio::test]
  async fn glob_subpath_imports_respects_tsconfig_paths_without_base_url_shadowing() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_file(
      &root.join("package.json"),
      r##"{ "imports": { "#x/*": "./shared/*", "#only-import/*": "./shared/*" } }"##,
    );
    write_file(
      &root.join("tsconfig.json"),
      r##"{ "compilerOptions": { "baseUrl": ".", "paths": { "#x/*": ["./override/*"] } } }"##,
    );
    let importer = root.join("src/main.ts");
    write_file(&importer, "");
    let importer_str = importer.to_str().unwrap();

    let imports_calls = Arc::new(AtomicUsize::new(0));
    let plugin = create_plugin(
      &root,
      true,
      None,
      subpath_imports_callback(&root, Arc::clone(&imports_calls)),
      None,
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );

    let mut glob_custom = CustomField::new();
    glob_custom.insert(ViteImportGlob, ViteImportGlobValue(true));
    let res = resolve(&plugin, "#x/*", Some(importer_str), glob_custom).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/override/*"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 0);

    // `baseUrl: "."` must not shadow `#only-import/*` in `package.json` `imports`.
    let mut glob_custom = CustomField::new();
    glob_custom.insert(ViteImportGlob, ViteImportGlobValue(true));
    let res = resolve(&plugin, "#only-import/*", Some(importer_str), glob_custom).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/*"), "{res:?}");
    assert_eq!(imports_calls.load(Ordering::SeqCst), 1);

    // With `tsconfig_paths: false`, `#x/*` resolves via `resolve_subpath_imports`.
    let disabled_calls = Arc::new(AtomicUsize::new(0));
    let disabled_plugin = create_plugin(
      &root,
      false,
      None,
      subpath_imports_callback(&root, Arc::clone(&disabled_calls)),
      None,
      "client",
      ResolveOptionsExternal::Vec(vec![]),
    );
    let mut glob_custom = CustomField::new();
    glob_custom.insert(ViteImportGlob, ViteImportGlobValue(true));
    let res = resolve(&disabled_plugin, "#x/*", Some(importer_str), glob_custom).await.unwrap();
    assert!(res.as_ref().unwrap().id.ends_with("/shared/*"), "{res:?}");
    assert_eq!(disabled_calls.load(Ordering::SeqCst), 1);
  }
}
