use std::{borrow::Cow, hash::Hash, sync::Arc};

use arcstr::ArcStr;
use rolldown_common::{EmittedAsset, Output};
use rolldown_plugin::{
  HookGenerateBundleArgs, HookNoopReturn, HookRenderBundleArgs, HookRenderBundleReturn, HookUsage,
  Plugin, PluginContext, PluginHookMeta, PluginOrder,
};
use rolldown_utils::{
  hash_placeholder::{HASH_PLACEHOLDER_LEFT_FINDER, find_hash_placeholders},
  pattern_filter::StringOrRegex,
  rustc_hash::FxHashMapExt as _,
  xxhash::encode_hash_with_base,
};
use rustc_hash::{FxHashMap, FxHashSet};
use xxhash_rust::xxh3::Xxh3;

#[derive(Debug, Default)]
pub struct ChunkImportMapPlugin {
  pub base_url: Option<String>,
  pub file_name: Option<String>,
  pub include: Option<Vec<StringOrRegex>>,
}

struct ChunkImportMapState {
  stable_names: FxHashMap<ArcStr, String>,
}

impl ChunkImportMapPlugin {
  fn is_included(&self, chunk_name: &str) -> bool {
    self.include.as_ref().is_none_or(|patterns| {
      patterns.iter().any(|pattern| match pattern {
        StringOrRegex::String(name) => name == chunk_name,
        StringOrRegex::Regex(regex) => regex.matches(chunk_name),
      })
    })
  }
}

fn digest(seed: u64, key: impl Hash) -> u128 {
  let mut hasher = Xxh3::with_seed(seed);
  key.hash(&mut hasher);
  hasher.digest128()
}

impl Plugin for ChunkImportMapPlugin {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:chunk-import-map")
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::RenderBundle | HookUsage::GenerateBundle
  }

  async fn render_bundle(
    &self,
    ctx: &PluginContext,
    mut args: HookRenderBundleArgs<'_>,
  ) -> HookRenderBundleReturn {
    let mut stable_names = FxHashMap::default();
    let mut placeholder_hashes = FxHashMap::default();
    let base = args.options.hash_characters.base();
    let mut used_names = FxHashSet::default();
    let mut used_digests = FxHashSet::default();
    // The install path holds package versions. Without it, an upgrade keeps the stable names. When
    // several versions of a package are installed, all but the first one need the full id.
    let mut path_digest = |seed, path: &str, id: &str| {
      let short = digest(seed, (true, path));
      if used_digests.insert(short) { short } else { digest(seed, (true, id)) }
    };
    for rendered in args.chunks() {
      let chunk = &rendered.chunk;
      let mut hash_placeholders =
        find_hash_placeholders(&chunk.filename, &HASH_PLACEHOLDER_LEFT_FINDER).peekable();
      if hash_placeholders.peek().is_none() || !self.is_included(&chunk.name) {
        continue;
      }
      let digest = match &chunk.facade_module_id {
        Some(module_id) if module_id.is_path() => {
          let id = module_id.stabilize(&args.options.cwd);
          path_digest(0, id.without_install_path(), id.as_str())
        }
        Some(module_id) => digest(0, (false, module_id.as_str())),
        None if used_names.insert(chunk.name.clone()) => digest(1, &chunk.name),
        None => {
          // See internal-docs/inline-common-chunks/implementation.md.
          let logical_chunk = &args.chunk_table[chunk.originate_from];
          let Some((is_path, path, id)) = logical_chunk
            .modules
            .iter()
            .map(|&idx| {
              let module = &args.module_table[idx];
              if module.id().is_path() {
                let id = module.stable_id();
                (true, id.without_install_path(), id.as_str())
              } else {
                (false, module.id().as_str(), module.id().as_str())
              }
            })
            .min()
          else {
            continue;
          };
          if is_path { path_digest(1, path, id) } else { digest(1, (false, id)) }
        }
      };
      let hash = encode_hash_with_base(&digest.to_le_bytes(), base);
      let mut chunk_id = chunk.filename.to_string();
      for (start, end, placeholder) in hash_placeholders {
        let hash = hash[..end - start].to_string();
        unsafe { chunk_id.as_bytes_mut()[start..end].copy_from_slice(hash.as_bytes()) };
        placeholder_hashes.insert(placeholder.to_owned(), hash);
      }
      stable_names.insert(chunk.filename.clone(), chunk_id);
    }

    if !placeholder_hashes.is_empty() {
      let mut replacements = Vec::new();
      for code in args.chunk_codes_mut() {
        replacements.extend(
          find_hash_placeholders(code, &HASH_PLACEHOLDER_LEFT_FINDER).filter_map(
            |(start, end, placeholder)| Some((start..end, placeholder_hashes.get(placeholder)?)),
          ),
        );
        if replacements.is_empty() {
          continue;
        }
        let code = Arc::make_mut(code);
        for (range, hash) in replacements.drain(..) {
          unsafe { code.as_bytes_mut()[range].copy_from_slice(hash.as_bytes()) };
        }
      }
    }
    // Keep the map in the output's context. See internal-docs/chunk-hash/implementation.md.
    ctx.meta().insert(Arc::new(ChunkImportMapState { stable_names }));
    Ok(None)
  }

  fn render_bundle_meta(&self) -> Option<PluginHookMeta> {
    // Run after user renderBundle hooks, which can add references using hash placeholders.
    Some(PluginHookMeta { order: Some(PluginOrder::PinPost), cache: None })
  }

  async fn generate_bundle(
    &self,
    ctx: &PluginContext,
    args: &mut HookGenerateBundleArgs<'_>,
  ) -> HookNoopReturn {
    let Some(state) = ctx.meta().get::<ChunkImportMapState>() else {
      return Ok(());
    };
    if state.stable_names.is_empty() {
      return Ok(());
    }

    let base_url = self.base_url.as_deref().unwrap_or("/");
    let mut chunk_import_map = FxHashMap::with_capacity(state.stable_names.len());
    for output in args.bundle.iter() {
      let Output::Chunk(chunk) = output else { continue };
      if let Some(v) = state.stable_names.get(chunk.preliminary_filename.as_str()) {
        chunk_import_map.insert(
          rolldown_utils::concat_string!(base_url, v.as_str()),
          rolldown_utils::concat_string!(base_url, chunk.filename),
        );
      }
    }

    ctx
      .emit_file_async(EmittedAsset {
        file_name: Some(
          self.file_name.as_ref().map_or(arcstr::literal!("importmap.json"), ArcStr::from),
        ),
        source: (serde_json::to_string(&serde_json::json!({ "imports": chunk_import_map }))?)
          .into(),
        ..Default::default()
      })
      .await?;

    Ok(())
  }

  fn generate_bundle_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: Some(PluginOrder::Pre), cache: None })
  }
}
