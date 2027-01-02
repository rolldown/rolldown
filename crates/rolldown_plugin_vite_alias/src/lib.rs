use std::sync::Arc;
use std::{borrow::Cow, path::Path};

use cow_utils::CowUtils;
use rolldown_plugin::{
  HookResolveIdOutput, HookUsage, Plugin, PluginContext, PluginContextResolveOptions,
  PluginHookMeta,
};
use rolldown_utils::pattern_filter::StringOrRegex;

#[derive(Debug, Default)]
pub struct ViteAliasPlugin {
  // We don't support `customResolver` and `resolverFunction`, it will generate many threadSafeFunction in queue,
  // and slowdown the performance, downstream user should fallback to js alias plugin when needs advance feature.
  pub entries: Vec<Alias>,
}

#[derive(Debug)]
pub struct Alias {
  pub find: StringOrRegex,
  pub replacement: String,
}

impl Plugin for ViteAliasPlugin {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-alias")
  }

  async fn resolve_id(
    &self,
    ctx: &PluginContext,
    args: &rolldown_plugin::HookResolveIdArgs<'_>,
  ) -> rolldown_plugin::HookResolveIdReturn {
    let importee = args.specifier;
    let Some(specifier) = self.entries.iter().find_map(|alias| match &alias.find {
      StringOrRegex::String(p) => {
        if importee.len() < p.len() {
          return None;
        }
        // A query suffix (e.g. `pkg/css/sub?url`) is not part of the aliased
        // path, so it also counts as a boundary: without it, a shorter
        // parent alias (`pkg/css`) would match first and rewrite the
        // specifier to `<parent replacement>/sub?url`.
        if importee == p
          || (importee.starts_with(p) && matches!(importee.as_bytes()[p.len()], b'/' | b'?'))
        {
          Some(importee.cow_replacen(p, &alias.replacement, 1))
        } else {
          None
        }
      }
      StringOrRegex::Regex(regex) => regex.try_replace(importee, &alias.replacement),
    }) else {
      return Ok(None);
    };

    let resolved_id = ctx
      .resolve(
        &specifier,
        args.importer,
        Some(PluginContextResolveOptions {
          skip_self: true,
          import_kind: args.kind,
          is_entry: args.is_entry,
          custom: Arc::clone(&args.custom),
          attributes: args.attributes.clone(),
        }),
      )
      .await?;

    Ok(Some(match resolved_id {
      Ok(resolved_id) => HookResolveIdOutput::from_resolved_id(resolved_id),
      Err(_) => {
        if !Path::new(specifier.as_ref()).is_absolute() {
          let message = format!(
            "rewrote {importee} to {specifier} but was not an absolute path and was not handled by other plugins. This will lead to duplicated modules for the same path. To avoid duplicating modules, you should resolve to an absolute path."
          );
          ctx.warn(rolldown_plugin::LogWithoutPlugin { message, ..Default::default() });
        }
        HookResolveIdOutput::from_id(specifier)
      }
    }))
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId
  }
}
