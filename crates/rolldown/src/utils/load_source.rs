use std::{borrow::Cow, path::Path};

use arcstr::ArcStr;
use rolldown_common::{
  EmittedAsset, ModuleId, ModuleIdx, ModuleType, NormalizedBundlerOptions, ResolvedId,
  SourcemapChainElement, StrOrBytes, WatchPath, side_effects::HookSideEffects,
};
use rolldown_fs::FileSystem;
use rolldown_plugin::{HookLoadArgs, PluginDriver, SharedModuleCacheRecorder};
use rolldown_utils::url::clean_url;
use rustc_hash::FxHashMap;

#[derive(Clone, Default)]
pub struct LoadMetadata {
  pub declared_module_size: Option<usize>,
  pub description: Option<ArcStr>,
}

#[expect(clippy::too_many_arguments)]
pub async fn load_source<Fs: FileSystem + Clone + 'static>(
  plugin_driver: &PluginDriver,
  resolved_id: &ResolvedId,
  fs: Fs,
  sourcemap_chain: &mut Vec<SourcemapChainElement>,
  side_effects: &mut Option<HookSideEffects>,
  metadata: &mut LoadMetadata,
  options: &NormalizedBundlerOptions,
  is_read_from_disk: &mut bool,
  module_idx: ModuleIdx,
  cache_recorder: Option<&SharedModuleCacheRecorder>,
  // The contents of the module file, when the persistent cache already read them for the module
  // key. Using them makes the module key match what is loaded, also if the file changes during the
  // build.
  preloaded: Option<Vec<u8>>,
) -> anyhow::Result<(StrOrBytes, ModuleType)> {
  let raw_id = resolved_id.id.raw_id();
  let (maybe_source, mut maybe_module_type) = if resolved_id.id.is_empty_module() {
    (Some(String::new()), Some(ModuleType::Empty))
  } else {
    plugin_driver
      .load(
        &HookLoadArgs {
          id: &resolved_id.id,
          raw_id,
          attributes: &resolved_id.attributes,
          source_phase: resolved_id.id.is_source_phase(),
          module_idx,
        },
        cache_recorder,
      )
      .await?
      .map(|load_hook_output| {
        sourcemap_chain.extend(load_hook_output.map.map(SourcemapChainElement::Load));
        if let Some(v) = load_hook_output.side_effects {
          plugin_driver.set_hook_side_effects(&resolved_id.id, *side_effects, v);
          *side_effects = Some(v);
        }
        metadata.declared_module_size = load_hook_output.declared_module_size;
        if let Some(description) = load_hook_output.description {
          if let Some(mut info) = plugin_driver.module_infos.get_mut(resolved_id.id.as_str()) {
            std::sync::Arc::make_mut(info.value_mut()).description = Some(description.clone());
          }
          metadata.description = Some(description);
        }
        (Some(load_hook_output.code.to_string()), load_hook_output.module_type)
      })
      .unwrap_or_default()
  };

  // A `type` attribute with a built-in meaning beats the file extension, but not the plugin.
  let attributes_module_type = resolved_id.attributes.module_type();
  if maybe_module_type.is_none() {
    maybe_module_type = attributes_module_type.clone();
  }
  if maybe_source.is_some() {
    *is_read_from_disk = false;
  }

  match (maybe_source, maybe_module_type) {
    (Some(source), Some(module_type)) => Ok((source.into(), module_type)),
    (source, None) => {
      // A plugin gives the code of a source phase module, so the extension of its file does not
      // tell the type of that code. See internal-docs/source-phase-imports/implementation.md.
      let guessed = if source.is_some() && resolved_id.id.is_source_phase() {
        None
      } else {
        get_module_loader_from_file_extension(raw_id, &options.module_types)
      };
      match (source, guessed) {
        (None, None) => {
          // - Unknown module type,
          // - No loader to load corresponding module
          // - User don't specify moduleTypeMapping, we treated it as JS
          Ok((StrOrBytes::Str(read_string(&resolved_id.id, fs, preloaded).await?), ModuleType::Js))
        }
        (source, Some(guessed)) => match &guessed {
          ModuleType::Base64 | ModuleType::Binary | ModuleType::Dataurl => Ok((
            StrOrBytes::Bytes(match source {
              Some(s) => s.into_bytes(),
              None => read_bytes(&resolved_id.id, fs, preloaded).await?,
            }),
            guessed,
          )),
          ModuleType::Copy => Err(anyhow::format_err!(
            "Encountered a module with type `copy`, but no plugin handled it. \
               If you configured this file's extension as `copy` in `moduleTypes`, \
               ensure the builtin copy-module plugin is enabled."
          ))?,
          ModuleType::Asset => Err(anyhow::format_err!(
            "Encountered a module with type `asset`, but no plugin handled it. \
               If you configured this file's extension as `asset` in `moduleTypes`, \
               ensure the builtin asset-module plugin is enabled."
          ))?,
          ModuleType::Js
          | ModuleType::Jsx
          | ModuleType::Ts
          | ModuleType::Tsx
          | ModuleType::Json
          | ModuleType::Text
          | ModuleType::Empty
          | ModuleType::Css
          | ModuleType::Custom(_) => Ok((
            StrOrBytes::Str(match source {
              Some(s) => s,
              None => read_string(&resolved_id.id, fs, preloaded).await?,
            }),
            guessed,
          )),
        },
        (Some(source), None) => Ok((StrOrBytes::Str(source), ModuleType::Js)),
      }
    }
    (None, Some(ty)) => {
      assert!(attributes_module_type.is_some(), "Invalid state");
      Ok((read_file_by_module_type(Path::new(raw_id), &ty, fs, preloaded).await?, ty))
    }
  }
}

/// Emits the file of a `new URL()` target in `importer` as an asset and returns the reference id
/// of the file. `None` for an external or ignored target.
/// See internal-docs/plugin-asset-module/implementation.md
pub async fn emit_new_url_asset<Fs: FileSystem + 'static>(
  plugin_driver: &PluginDriver,
  options: &NormalizedBundlerOptions,
  importer: ModuleIdx,
  resolved_id: &ResolvedId,
  fs: Fs,
) -> anyhow::Result<Option<ArcStr>> {
  if resolved_id.external.is_external() || resolved_id.id.is_empty_module() {
    return Ok(None);
  }
  let clean_id = clean_url(resolved_id.id.raw_id());
  plugin_driver.watch_files.insert(clean_id.into());
  // A change to the file rebuilds the importer, which emits the file again.
  plugin_driver.add_transform_dependency(importer, WatchPath::new(clean_id, &options.cwd));
  let path = Path::new(clean_id).to_path_buf();
  let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("asset").to_string();
  let original_file_name =
    path.strip_prefix(&options.cwd).unwrap_or(&path).to_string_lossy().into_owned();
  let source = read_file_by_module_type(&path, &ModuleType::Binary, fs, None).await?;
  let file = EmittedAsset {
    name: Some(file_name),
    original_file_name: Some(original_file_name),
    source,
    ..Default::default()
  };
  let asset_filename = options.asset_filename_with_file(&file).await?;
  let sanitized_file_name = options.sanitize_file_name_with_file(&file).await?;
  let reference_id =
    plugin_driver.file_emitter.emit_file(file, asset_filename, sanitized_file_name)?;
  Ok(Some(reference_id))
}

/// ref: https://github.com/evanw/esbuild/blob/9c13ae1f06dfa909eb4a53882e3b7e4216a503fe/internal/bundler/bundler.go#L1161-L1183
fn get_module_loader_from_file_extension<S: AsRef<str>>(
  id: S,
  module_types: &FxHashMap<Cow<'static, str>, ModuleType>,
) -> Option<ModuleType> {
  let id = id.as_ref();
  for i in memchr::memchr_iter(b'.', id.as_bytes()) {
    if let Some(ty) = module_types.get(&id[i + 1..]) {
      return Some(ty.clone());
    }
  }
  None
}

fn string_from_bytes(bytes: Vec<u8>) -> anyhow::Result<String> {
  String::from_utf8(bytes).map_err(|_| {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8")
      .into()
  })
}

async fn read_string<Fs: FileSystem + 'static>(
  id: &ModuleId,
  fs: Fs,
  preloaded: Option<Vec<u8>>,
) -> anyhow::Result<String> {
  if let Some(bytes) = preloaded {
    return string_from_bytes(bytes);
  }
  #[cfg(not(target_family = "wasm"))]
  {
    let id = id.clone();
    Ok(
      rolldown_utils::futures::read_on_io_pool(move || fs.read_to_string(Path::new(id.raw_id())))
        .await?,
    )
  }
  #[cfg(target_family = "wasm")]
  {
    Ok(fs.read_to_string(Path::new(id.raw_id()))?)
  }
}

async fn read_bytes<Fs: FileSystem + 'static>(
  id: &ModuleId,
  fs: Fs,
  preloaded: Option<Vec<u8>>,
) -> anyhow::Result<Vec<u8>> {
  if let Some(bytes) = preloaded {
    return Ok(bytes);
  }
  #[cfg(target_family = "wasm")]
  {
    Ok(fs.read(Path::new(id.raw_id()))?)
  }
  #[cfg(not(target_family = "wasm"))]
  {
    let id = id.clone();
    Ok(rolldown_utils::futures::read_on_io_pool(move || fs.read(Path::new(id.raw_id()))).await?)
  }
}

async fn read_file_by_module_type<Fs: FileSystem + 'static>(
  path: impl AsRef<Path>,
  ty: &ModuleType,
  fs: Fs,
  preloaded: Option<Vec<u8>>,
) -> anyhow::Result<StrOrBytes> {
  if let Some(bytes) = preloaded.filter(|_| !matches!(ty, ModuleType::Asset)) {
    return match ty {
      ModuleType::Base64 | ModuleType::Binary | ModuleType::Dataurl => Ok(StrOrBytes::Bytes(bytes)),
      _ => Ok(StrOrBytes::Str(string_from_bytes(bytes)?)),
    };
  }
  let path = path.as_ref();
  match ty {
    ModuleType::Js
    | ModuleType::Jsx
    | ModuleType::Ts
    | ModuleType::Tsx
    | ModuleType::Json
    | ModuleType::Css
    | ModuleType::Empty
    | ModuleType::Copy
    | ModuleType::Custom(_)
    | ModuleType::Text => Ok(StrOrBytes::Str({
      #[cfg(target_family = "wasm")]
      {
        fs.read_to_string(path)?
      }
      #[cfg(not(target_family = "wasm"))]
      {
        let path = path.to_path_buf();
        rolldown_utils::futures::read_on_io_pool(move || fs.read_to_string(&path)).await?
      }
    })),
    ModuleType::Asset => Err(anyhow::format_err!(
      "Encountered a module with type `asset` in read_file_by_module_type. \
         Asset modules should be handled by the builtin asset-module plugin."
    ))?,
    ModuleType::Base64 | ModuleType::Binary | ModuleType::Dataurl => Ok(StrOrBytes::Bytes({
      #[cfg(target_family = "wasm")]
      {
        fs.read(path)?
      }
      #[cfg(not(target_family = "wasm"))]
      {
        let path = path.to_path_buf();
        rolldown_utils::futures::read_on_io_pool(move || fs.read(&path)).await?
      }
    })),
  }
}
