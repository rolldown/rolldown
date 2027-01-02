use std::{
  borrow::Cow,
  path::{Component, Path},
};

use arcstr::ArcStr;
use oxc::ast::ast::{Comment, CommentKind};
use percent_encoding::percent_decode_str;
use rolldown_common::{
  EmittedAsset, ModuleId, ModuleIdx, ModuleType, NormalizedBundlerOptions, ResolvedId,
  SourcemapChainElement, StrOrBytes, WatchPath, side_effects::HookSideEffects,
};
use rolldown_fs::FileSystem;
use rolldown_plugin::{FileStamp, HookLoadArgs, PluginDriver, SharedModuleCacheRecorder};
use rolldown_sourcemap::{SourceMap, resolve_sources_against_module, sourcemap_from_json};
use rolldown_utils::{dataurl::parse_data_url, url::clean_url};
use rustc_hash::FxHashMap;

#[expect(clippy::too_many_arguments)]
pub async fn load_source<Fs: FileSystem + Clone + 'static>(
  plugin_driver: &PluginDriver,
  resolved_id: &ResolvedId,
  fs: Fs,
  sourcemap_chain: &mut Vec<SourcemapChainElement>,
  side_effects: &mut Option<HookSideEffects>,
  declared_module_size: &mut Option<usize>,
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
        if let Some(v) = load_hook_output.declared_module_size {
          *declared_module_size = Some(v);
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

/// Use the parser's comments so a directive inside a string cannot trigger a file read.
pub fn input_sourcemap_url<'a>(source: &'a str, comments: &[Comment]) -> Option<&'a str> {
  for comment in comments.iter().rev() {
    if !matches!(comment.kind, CommentKind::Line | CommentKind::SingleLineBlock) {
      continue;
    }
    let text = comment.content_span().source_text(source);
    let Some(rest) = text
      .strip_prefix(['#', '@'])
      .map(|s| s.trim_start_matches([' ', '\t']))
      .and_then(|s| s.strip_prefix("sourceMappingURL="))
    else {
      continue;
    };
    // Only the last `sourceMappingURL=` directive counts; an empty or malformed one
    // overrides earlier directives rather than falling back to them.
    let url = rest.trim_end_matches([' ', '\t', '\r']);
    return (!url.is_empty() && !url.contains(char::is_whitespace)).then_some(url);
  }
  None
}

fn resolve_relative_sourcemap_path(url: &str) -> Option<Cow<'_, str>> {
  // Only local, relative references. A hidden map has no directive and is never probed.
  let path = clean_url(url);
  if path.is_empty() || path.contains(':') {
    return None;
  }
  let path = percent_decode_str(path).decode_utf8().ok()?;
  let as_path = Path::new(path.as_ref());
  if path.is_empty()
    || path.starts_with(['/', '\\'])
    || path.ends_with(['/', '\\'])
    || matches!(path.rsplit(['/', '\\']).next(), None | Some("" | "." | ".."))
    || path.chars().any(|c| matches!(c, ':' | '\0') || c.is_control())
    || as_path.components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    || !matches!(as_path.components().next_back(), Some(Component::Normal(_)))
  {
    return None;
  }
  Some(path)
}

enum SidecarRead {
  Content(String),
  WatchExisting,
  WatchMissing,
  Skip,
}

fn read_sidecar_sourcemap_sync<Fs: FileSystem>(path: &Path, fs: &Fs) -> SidecarRead {
  // Check metadata before reading so FIFOs, character/block devices (e.g. `/dev/null`,
  // `/dev/zero`, Windows `CON`/`NUL`), directories (including Windows `PermissionDenied` and
  // `MemoryFileSystem`), sockets, and symlinks to non-regular entries are skipped without
  // blocking, reading unbounded streams, or polluting `watch_files`/`transform_dependencies`.
  // Missing paths also short-circuit in a single metadata call.
  match fs.metadata(path) {
    Ok(meta) if !meta.is_file() => return SidecarRead::Skip,
    Ok(_) => {}
    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return SidecarRead::WatchMissing,
    Err(_) => return SidecarRead::Skip,
  }
  match fs.read_to_string(path) {
    Ok(json) => SidecarRead::Content(json),
    Err(err) if err.kind() == std::io::ErrorKind::NotFound => SidecarRead::WatchMissing,
    Err(err) if err.kind() == std::io::ErrorKind::InvalidData => match fs.metadata(path) {
      Ok(meta) if meta.is_file() => SidecarRead::WatchExisting,
      Err(meta_err) if meta_err.kind() == std::io::ErrorKind::NotFound => SidecarRead::WatchMissing,
      _ => SidecarRead::Skip,
    },
    Err(_) => SidecarRead::Skip,
  }
}

async fn read_sidecar_sourcemap<Fs: FileSystem + 'static>(id: &ModuleId, fs: Fs) -> SidecarRead {
  #[cfg(not(target_family = "wasm"))]
  {
    let id = id.clone();
    rolldown_utils::futures::read_on_io_pool(move || {
      read_sidecar_sourcemap_sync(Path::new(id.raw_id()), &fs)
    })
    .await
  }
  #[cfg(target_family = "wasm")]
  {
    read_sidecar_sourcemap_sync(Path::new(id.raw_id()), &fs)
  }
}

pub async fn load_input_sourcemap<Fs: FileSystem + 'static>(
  url: &str,
  id: &ModuleId,
  module_idx: ModuleIdx,
  plugin_driver: &PluginDriver,
  fs: Fs,
) -> Option<SourceMap> {
  if url.starts_with("data:") {
    let data = parse_data_url(url)?;
    if data.mime != "application/json" {
      return None;
    }
    let json = if data.is_base64 {
      Cow::Owned(String::from_utf8(base64_simd::STANDARD.decode_to_vec(data.data).ok()?).ok()?)
    } else {
      percent_decode_str(data.data).decode_utf8().ok()?
    };
    return sourcemap_from_json(&json);
  }

  let path = resolve_relative_sourcemap_path(url)?;
  let dependency = WatchPath::new(path.as_ref(), id.as_path()?.parent()?);
  dependency.as_path().file_name()?;
  let map_id = ModuleId::new(dependency.as_path().to_str()?);
  let read_stamp = plugin_driver.watch_files.stamp(map_id.as_str());
  let register_watch = |expected_stamp: Option<FileStamp>| {
    if let Some(stamp) = expected_stamp {
      plugin_driver.watch_files.insert_with_stamp(map_id.as_arc_str().clone(), stamp);
    } else {
      plugin_driver.watch_files.insert(map_id.as_arc_str().clone());
    }
    plugin_driver.add_transform_dependency(module_idx, dependency);
  };
  let json = match read_sidecar_sourcemap(&map_id, fs).await {
    SidecarRead::Content(json) => {
      register_watch(read_stamp.filter(|stamp| matches!(stamp, FileStamp::File { .. })));
      json
    }
    SidecarRead::WatchExisting => {
      register_watch(read_stamp.filter(|stamp| matches!(stamp, FileStamp::File { .. })));
      return None;
    }
    SidecarRead::WatchMissing => {
      register_watch(read_stamp.filter(|stamp| matches!(stamp, FileStamp::Missing)));
      return None;
    }
    SidecarRead::Skip => return None,
  };
  let map = sourcemap_from_json(&json)?;
  // The map may be in a different directory from the module.
  Some(resolve_sources_against_module(&map, map_id.raw_id()).unwrap_or(map))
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

#[cfg(test)]
mod tests {
  use oxc::{allocator::Allocator, parser::Parser, span::SourceType};

  use super::{input_sourcemap_url, resolve_relative_sourcemap_path};

  fn parse_url(source: &str, source_type: SourceType) -> Option<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    input_sourcemap_url(source, &parsed.program.comments).map(str::to_owned)
  }

  #[test]
  fn input_sourcemap_url_parses_valid_directives_and_respects_last_directive() {
    let esm = SourceType::mjs();
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n", esm).as_deref(),
      Some("a.map")
    );
    assert_eq!(
      parse_url("export {};\n//@ sourceMappingURL=a.map   \r\n", esm).as_deref(),
      Some("a.map")
    );
    assert_eq!(
      parse_url("export {};\n/*# sourceMappingURL=a.map */\n", esm).as_deref(),
      Some("a.map")
    );
    assert_eq!(
      parse_url("export {};\n/*@ sourceMappingURL=a.map */\n", esm).as_deref(),
      Some("a.map")
    );
    assert_eq!(
      parse_url(
        "export {};\n//# sourceMappingURL=first.map\n//# sourceMappingURL=second.map\n",
        esm
      )
      .as_deref(),
      Some("second.map")
    );
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=first.map\n// ordinary comment\n", esm)
        .as_deref(),
      Some("first.map")
    );
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=first.map\n//# sourceURL=virtual.js\n", esm)
        .as_deref(),
      Some("first.map")
    );
  }

  #[test]
  fn input_sourcemap_url_rejects_html_multiline_and_trailing_invalid_directives() {
    let esm = SourceType::mjs();
    let script = SourceType::cjs();

    // HTML Annex B comments in script mode must never match.
    assert_eq!(parse_url("<!--# sourceMappingURL=a.map\n1;\n", script), None);
    assert_eq!(parse_url("--># sourceMappingURL=a.map\n1;\n", script), None);
    // An HTML comment after a valid directive is not a directive itself.
    assert_eq!(
      parse_url("1;\n//# sourceMappingURL=a.map\n<!--# sourceMappingURL=b.map\n", script)
        .as_deref(),
      Some("a.map")
    );

    // Multi-line block comments must never match.
    assert_eq!(parse_url("/*#\nsourceMappingURL=a.map\n*/\n", esm), None);
    assert_eq!(parse_url("/*@\nsourceMappingURL=a.map\n*/\n", esm), None);
    assert_eq!(parse_url("/*# sourceMappingURL=a.map\n*/\n", esm), None);
    // A multi-line block comment after a valid directive is not a directive itself.
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n/*# sourceMappingURL=b.map\n*/\n", esm)
        .as_deref(),
      Some("a.map")
    );

    // Trailing empty or malformed directives override earlier ones rather than falling back.
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n//# sourceMappingURL=\n", esm),
      None
    );
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n//# sourceMappingURL=   \n", esm),
      None
    );
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n//# sourceMappingURL=bad url\n", esm),
      None
    );
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n/*# sourceMappingURL= */\n", esm),
      None
    );
    assert_eq!(
      parse_url("export {};\n//# sourceMappingURL=a.map\n/*# sourceMappingURL=bad url */\n", esm),
      None
    );
  }

  #[test]
  fn resolve_relative_sourcemap_path_validates_after_percent_decoding() {
    assert_eq!(resolve_relative_sourcemap_path("stage.mjs.map").as_deref(), Some("stage.mjs.map"));
    assert_eq!(
      resolve_relative_sourcemap_path("../maps/space%20%23%3F%25%20caf%C3%A9.map?v=9").as_deref(),
      Some("../maps/space #?% café.map")
    );
    assert_eq!(
      resolve_relative_sourcemap_path("stage.mjs.map?t=12:30#frag").as_deref(),
      Some("stage.mjs.map")
    );

    for rejected in [
      "",
      "?only-query",
      "#only-hash",
      "https://example.com/stage.mjs.map",
      "file:///tmp/stage.mjs.map",
      "C:foo.map",
      "C:/foo.map",
      "C:\\foo.map",
      "C%3Afoo.map",
      "c%3afoo.map",
      "sub/C%3Afoo.map",
      "file%3A///tmp/stage.mjs.map",
      "stage%00.mjs.map",
      "stage%0A.mjs.map",
      "stage%0D.mjs.map",
      "stage%09.mjs.map",
      "stage%1F.mjs.map",
      "stage%7F.mjs.map",
      "stage%C2%85.mjs.map",
      "stage%FF.mjs.map",
      "%C0%AFstage.mjs.map",
      "/abs/stage.mjs.map",
      "%2Fabs/stage.mjs.map",
      "\\abs\\stage.mjs.map",
      "%5Cabs%5Cstage.mjs.map",
      "//host/stage.mjs.map",
      "%2F%2Fhost/stage.mjs.map",
    ] {
      assert_eq!(
        resolve_relative_sourcemap_path(rejected),
        None,
        "expected `{rejected}` to be rejected"
      );
    }
  }

  #[test]
  fn resolve_relative_sourcemap_path_rejects_directory_and_root_directives() {
    for accepted in [
      "./stage.mjs.map",
      "../maps/stage.mjs.map",
      "a/./b/../stage.mjs.map",
      "..hidden.map",
      ".hidden.map",
    ] {
      assert_eq!(
        resolve_relative_sourcemap_path(accepted).as_deref(),
        Some(accepted),
        "expected `{accepted}` to be accepted"
      );
    }

    for rejected in [
      ".",
      "./",
      "..",
      "../",
      "../../../../../../../../../../../..",
      "maps/",
      "maps/.",
      "maps/./",
      "maps/..",
      "maps/../",
      "maps/sub/..",
      "maps/sub/../",
      "maps\\",
      "maps\\.",
      "maps\\sub\\..",
      "%2E",
      "%2E%2E",
      "maps%2F",
      "maps%5C",
      "maps/%2E",
      "maps/sub/%2E%2E",
      ".?v=1",
      "..#frag",
      "maps/#frag",
      "maps/sub/..?v=1",
    ] {
      assert_eq!(
        resolve_relative_sourcemap_path(rejected),
        None,
        "expected directory/root path `{rejected}` to be rejected"
      );
    }
  }

  #[tokio::test]
  async fn load_input_sourcemap_skips_directories_and_watches_missing_files() {
    use rolldown_common::{BundleMode, BundlerOptions, ModuleId, ModuleIdx, WatcherChangeKind};
    use rolldown_fs::{OsFileSystem, OxcResolverFileSystem as _};

    use crate::{BundleFactory, BundleFactoryOptions};

    let tmp = rolldown_workspace::TestDir::new("rolldown-load-input-sourcemap-dir");
    let dir = dunce::canonicalize(tmp.path()).unwrap();
    std::fs::create_dir_all(dir.join("maps/sub")).unwrap();
    std::fs::write(
      dir.join("valid.map"),
      r#"{"version":3,"sources":["orig.ts"],"names":[],"mappings":"AAAA"}"#,
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("maps"), dir.join("maps-link")).unwrap();

    let mut factory = BundleFactory::new(BundleFactoryOptions {
      bundler_options: BundlerOptions { cwd: Some(dir.clone()), ..Default::default() },
      disable_tracing_setup: true,
      ..Default::default()
    })
    .unwrap();
    factory.plugin_driver_factory.stamp_watch_files = true;
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).unwrap();
    let module_id = ModuleId::new(dir.join("stage.mjs").to_str().unwrap());
    let module_idx = ModuleIdx::from_usize(0);
    let fs = OsFileSystem::new(false);

    // Every directory-like directive and every existing directory (including symlinked dirs)
    // must return `None` without registering anything in `watch_files` or `transform_dependencies`.
    let mut skipped_urls = vec![
      ".",
      "./",
      "..",
      "../",
      "../../../../../../../../../../../..",
      "maps/",
      "maps/.",
      "maps/sub/..",
      "maps",
      "%2E",
      "%2E%2E",
      "maps%2F",
      "maps%5C",
    ];
    #[cfg(unix)]
    skipped_urls.push("maps-link");

    for url in skipped_urls {
      let map =
        super::load_input_sourcemap(url, &module_id, module_idx, &bundle.plugin_driver, fs.clone())
          .await;
      assert!(map.is_none(), "expected None for directory directive `{url}`");
      assert!(
        bundle.plugin_driver.watch_files.is_empty(),
        "must not watch anything for `{url}`, got {:?}",
        bundle.plugin_driver.watch_files.files()
      );
      assert!(
        bundle.plugin_driver.transform_dependencies.is_empty(),
        "must not add transform dependency for `{url}`"
      );
    }

    // A missing regular file path must still be watched and tracked as a transform dependency
    // with a `Missing` stamp so creating it later triggers a rebuild.
    let missing_path = dir.join("missing.map");
    let map = super::load_input_sourcemap(
      "missing.map",
      &module_id,
      module_idx,
      &bundle.plugin_driver,
      fs.clone(),
    )
    .await;
    assert!(map.is_none());
    assert!(bundle.plugin_driver.watch_files.contains(missing_path.to_str().unwrap()));
    assert!(
      bundle
        .plugin_driver
        .transform_dependencies
        .get(&module_idx)
        .is_some_and(|deps| deps.contains(missing_path.as_path()))
    );
    std::fs::write(&missing_path, r#"{"version":3,"sources":[],"names":[],"mappings":""}"#)
      .unwrap();
    assert_eq!(
      bundle.plugin_driver.watch_files.change_since_added(missing_path.to_str().unwrap()),
      Some(WatcherChangeKind::Create)
    );

    // An existing regular file is loaded, watched, and registered as a transform dependency.
    let valid_path = dir.join("valid.map");
    let map = super::load_input_sourcemap(
      "valid.map",
      &module_id,
      module_idx,
      &bundle.plugin_driver,
      fs.clone(),
    )
    .await;
    assert!(map.is_some());
    assert!(bundle.plugin_driver.watch_files.contains(valid_path.to_str().unwrap()));
    assert!(
      bundle
        .plugin_driver
        .transform_dependencies
        .get(&module_idx)
        .is_some_and(|deps| deps.contains(valid_path.as_path()))
    );

    // An existing regular file with invalid UTF-8 returns `None` but stays watched with a `File`
    // stamp so repairing it later triggers an update rebuild.
    let invalid_utf8_path = dir.join("invalid-utf8.map");
    std::fs::write(&invalid_utf8_path, [0xff, 0xfe]).unwrap();
    let map = super::load_input_sourcemap(
      "invalid-utf8.map",
      &module_id,
      module_idx,
      &bundle.plugin_driver,
      fs,
    )
    .await;
    assert!(map.is_none());
    assert!(bundle.plugin_driver.watch_files.contains(invalid_utf8_path.to_str().unwrap()));
    assert!(
      bundle
        .plugin_driver
        .transform_dependencies
        .get(&module_idx)
        .is_some_and(|deps| deps.contains(invalid_utf8_path.as_path()))
    );
    std::fs::write(&invalid_utf8_path, r#"{"version":3,"sources":[],"names":[],"mappings":""}"#)
      .unwrap();
    assert_eq!(
      bundle.plugin_driver.watch_files.change_since_added(invalid_utf8_path.to_str().unwrap()),
      Some(WatcherChangeKind::Update)
    );
  }

  #[cfg(unix)]
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn load_input_sourcemap_skips_non_regular_unix_entries_and_symlink_loops() {
    use std::{
      os::unix::{fs::PermissionsExt as _, net::UnixListener},
      sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
      },
      time::Duration,
    };

    use rolldown_common::{BundleMode, BundlerOptions, ModuleId, ModuleIdx, WatcherChangeKind};
    use rolldown_fs::{OsFileSystem, OxcResolverFileSystem as _};

    use crate::{BundleFactory, BundleFactoryOptions};

    struct RestoreMode(std::path::PathBuf, u32);
    impl Drop for RestoreMode {
      fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1));
      }
    }

    let tmp = rolldown_workspace::TestDir::new("rd5561nr");
    let dir = dunce::canonicalize(tmp.path()).unwrap();

    // Create a FIFO and a symlink pointing to the FIFO.
    let fifo = dir.join("stage.mjs.map");
    assert!(
      std::process::Command::new("mkfifo").arg(&fifo).status().expect("run mkfifo").success()
    );
    std::os::unix::fs::symlink(&fifo, dir.join("fifo-link.map")).unwrap();

    // Create symlinks to `/dev/null` and `/dev/zero`, a Unix domain socket, symlink loops,
    // a regular file + symlink to it, and a dangling symlink.
    std::os::unix::fs::symlink("/dev/null", dir.join("null-link.map")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", dir.join("zero-link.map")).unwrap();
    let _sock = UnixListener::bind(dir.join("s.map")).unwrap();
    std::os::unix::fs::symlink(dir.join("self-loop.map"), dir.join("self-loop.map")).unwrap();
    std::os::unix::fs::symlink(dir.join("loop-b.map"), dir.join("loop-a.map")).unwrap();
    std::os::unix::fs::symlink(dir.join("loop-a.map"), dir.join("loop-b.map")).unwrap();

    let valid_target = dir.join("valid.map");
    std::fs::write(
      &valid_target,
      r#"{"version":3,"sources":["orig.ts"],"names":[],"mappings":"AAAA"}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&valid_target, dir.join("valid-link.map")).unwrap();
    std::os::unix::fs::symlink(dir.join("missing-target.map"), dir.join("dangling.map")).unwrap();

    // Create an inaccessible directory and an unreadable regular file (guarded for non-root).
    let noaccess_dir = dir.join("noaccess");
    std::fs::create_dir(&noaccess_dir).unwrap();
    std::fs::write(noaccess_dir.join("secret.map"), "{}").unwrap();
    std::fs::set_permissions(&noaccess_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _restore_dir = RestoreMode(noaccess_dir.clone(), 0o700);

    let unreadable_file = dir.join("unreadable.map");
    std::fs::write(&unreadable_file, "{}").unwrap();
    std::fs::set_permissions(&unreadable_file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _restore_file = RestoreMode(unreadable_file.clone(), 0o600);

    let mut factory = BundleFactory::new(BundleFactoryOptions {
      bundler_options: BundlerOptions { cwd: Some(dir.clone()), ..Default::default() },
      disable_tracing_setup: true,
      ..Default::default()
    })
    .unwrap();
    factory.plugin_driver_factory.stamp_watch_files = true;
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).unwrap();
    let module_id = ModuleId::new(dir.join("stage.mjs").to_str().unwrap());
    let module_idx = ModuleIdx::from_usize(0);
    let fs = OsFileSystem::new(false);

    // FIFO and symlink-to-FIFO must return immediately without opening/blocking on the pipe.
    for fifo_url in ["stage.mjs.map", "fifo-link.map"] {
      let (tx, rx) = std::sync::mpsc::channel::<()>();
      let hung = Arc::new(AtomicBool::new(false));
      let (hung_bg, fifo_bg) = (Arc::clone(&hung), fifo.clone());
      let rescue = std::thread::spawn(move || {
        use std::os::unix::fs::OpenOptionsExt as _;
        while matches!(
          rx.recv_timeout(Duration::from_millis(200)),
          Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
          if std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo_bg)
            .is_ok()
          {
            hung_bg.store(true, Ordering::SeqCst);
            break;
          }
        }
      });
      let map = super::load_input_sourcemap(
        fifo_url,
        &module_id,
        module_idx,
        &bundle.plugin_driver,
        fs.clone(),
      )
      .await;
      let _ = tx.send(());
      rescue.join().unwrap();
      assert!(!hung.load(Ordering::SeqCst), "must never block on FIFO `{fifo_url}`");
      assert!(map.is_none(), "expected None for FIFO `{fifo_url}`");
      assert!(
        bundle.plugin_driver.watch_files.is_empty(),
        "must not watch FIFO `{fifo_url}`, got {:?}",
        bundle.plugin_driver.watch_files.files()
      );
      assert!(
        bundle.plugin_driver.transform_dependencies.is_empty(),
        "must not add transform dependency for FIFO `{fifo_url}`"
      );
    }

    // Character devices, sockets, symlink loops, and `ENOTDIR` paths must all skip cleanly
    // without watching or adding transform dependencies.
    let mut skipped_urls = vec![
      "../../../../../../../../../../../../dev/null",
      "null-link.map",
      "../../../../../../../../../../../../dev/zero",
      "zero-link.map",
      "s.map",
      "self-loop.map",
      "loop-a.map",
      "valid.map/not-a-dir.map",
    ];
    if std::fs::metadata(noaccess_dir.join("secret.map")).is_err() {
      skipped_urls.push("noaccess/secret.map");
    }
    if std::fs::read_to_string(&unreadable_file).is_err() {
      skipped_urls.push("unreadable.map");
    }

    for url in skipped_urls {
      let map =
        super::load_input_sourcemap(url, &module_id, module_idx, &bundle.plugin_driver, fs.clone())
          .await;
      assert!(map.is_none(), "expected None for non-regular/inaccessible entry `{url}`");
      assert!(
        bundle.plugin_driver.watch_files.is_empty(),
        "must not watch `{url}`, got {:?}",
        bundle.plugin_driver.watch_files.files()
      );
      assert!(
        bundle.plugin_driver.transform_dependencies.is_empty(),
        "must not add transform dependency for `{url}`"
      );
    }

    // Symlink to regular `.map` file still loads, watches, and registers as transform dependency.
    let valid_link = dir.join("valid-link.map");
    let map = super::load_input_sourcemap(
      "valid-link.map",
      &module_id,
      module_idx,
      &bundle.plugin_driver,
      fs.clone(),
    )
    .await;
    assert!(map.is_some(), "expected symlink to regular .map file to load");
    assert!(bundle.plugin_driver.watch_files.contains(valid_link.to_str().unwrap()));
    assert!(
      bundle
        .plugin_driver
        .transform_dependencies
        .get(&module_idx)
        .is_some_and(|deps| deps.contains(valid_link.as_path()))
    );

    // Dangling symlink registers as `WatchMissing` so creating its target triggers a rebuild.
    let dangling_path = dir.join("dangling.map");
    let map = super::load_input_sourcemap(
      "dangling.map",
      &module_id,
      module_idx,
      &bundle.plugin_driver,
      fs,
    )
    .await;
    assert!(map.is_none());
    assert!(bundle.plugin_driver.watch_files.contains(dangling_path.to_str().unwrap()));
    assert!(
      bundle
        .plugin_driver
        .transform_dependencies
        .get(&module_idx)
        .is_some_and(|deps| deps.contains(dangling_path.as_path()))
    );
    std::fs::write(
      dir.join("missing-target.map"),
      r#"{"version":3,"sources":[],"names":[],"mappings":""}"#,
    )
    .unwrap();
    assert_eq!(
      bundle.plugin_driver.watch_files.change_since_added(dangling_path.to_str().unwrap()),
      Some(WatcherChangeKind::Create)
    );
  }
}
