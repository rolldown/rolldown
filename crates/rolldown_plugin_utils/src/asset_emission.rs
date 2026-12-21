use std::{
  path::{Path, PathBuf},
  sync::Arc,
};

use arcstr::ArcStr;
use memchr::memmem;
use rolldown_common::{EmittedAsset, StrOrBytes};
use rolldown_plugin::{
  HookRenderChunkArgs, HookRenderChunkOutput, HookTransformOutputMap, PluginContext,
};
use rolldown_std_utils::relative_path_as_js_specifier;
use rolldown_utils::{ecmascript::to_ecma_string_literal, futures::spawn_blocking};
use string_wizard::{MagicString, SourceMapOptions};

/// Reads the file at `clean_id` and emits it as an asset.
pub async fn emit_asset(
  ctx: &PluginContext,
  clean_id: &str,
  read_error: impl FnOnce(std::io::Error) -> anyhow::Error,
) -> anyhow::Result<ArcStr> {
  let bytes = read_asset(clean_id, read_error).await?;
  emit_asset_bytes(ctx, clean_id, bytes).await
}

/// Reads the file at `clean_id`, for a plugin that checks the content before
/// [`emit_asset_bytes`].
pub async fn read_asset(
  clean_id: &str,
  read_error: impl FnOnce(std::io::Error) -> anyhow::Error,
) -> anyhow::Result<Vec<u8>> {
  let read_path = PathBuf::from(clean_id);
  spawn_blocking(move || std::fs::read(read_path))
    .await
    .map_err(|e| anyhow::anyhow!("Failed to join asset read for {clean_id}: {e}"))?
    .map_err(read_error)
}

/// Emits `bytes`, the content of the file at `clean_id`, as an asset.
pub async fn emit_asset_bytes(
  ctx: &PluginContext,
  clean_id: &str,
  bytes: Vec<u8>,
) -> anyhow::Result<ArcStr> {
  let path = Path::new(clean_id);
  let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("asset").to_string();
  let original_file_name =
    path.strip_prefix(ctx.cwd()).unwrap_or(path).to_string_lossy().into_owned();

  let reference_id = ctx
    .emit_file_async(EmittedAsset {
      name: Some(file_name),
      original_file_name: Some(original_file_name),
      source: StrOrBytes::Bytes(bytes),
      ..Default::default()
    })
    .await?;

  Ok(reference_id)
}

pub fn rewrite_emitted_asset_references(
  ctx: &PluginContext,
  args: &HookRenderChunkArgs<'_>,
  prefix: &str,
) -> Option<HookRenderChunkOutput> {
  if !args.code.contains(prefix) {
    return None;
  }

  let chunk_filename = &args.chunk.filename;
  let code = args.code.as_str();
  let mut magic_string = MagicString::new(code);
  let mut changed = false;
  let finder = memmem::find_iter(code.as_bytes(), prefix.as_bytes());

  for abs_pos in finder {
    let after_prefix = abs_pos + prefix.len();
    let rest = &code[after_prefix..];
    let ref_end = rest.find(['"', '\'']).unwrap_or(rest.len());
    let ref_id = &rest[..ref_end];

    if ref_id.is_empty() {
      continue;
    }

    let Ok(asset_filename) = ctx.get_file_name(ref_id) else {
      continue;
    };
    let relative = compute_relative_path(chunk_filename, &asset_filename);
    let end = after_prefix + ref_end;
    let quote = code.as_bytes().get(end);
    let (start, end, replacement) = if abs_pos > 0 && quote == Some(&code.as_bytes()[abs_pos - 1]) {
      (abs_pos - 1, end + 1, to_ecma_string_literal(&relative, false))
    } else {
      (abs_pos, end, relative)
    };

    #[expect(clippy::cast_possible_truncation)]
    if magic_string.update(start as u32, end as u32, replacement).is_ok() {
      changed = true;
    }
  }

  if changed {
    Some(HookRenderChunkOutput {
      code: magic_string.to_string(),
      map: HookTransformOutputMap::from_if_enabled(args.options.sourcemap.is_some(), || {
        magic_string.source_map(SourceMapOptions {
          hires: string_wizard::Hires::Boundary,
          include_content: false,
          source: Arc::from(args.chunk.filename.as_str()),
        })
      }),
      source_type: None,
    })
  } else {
    None
  }
}

fn compute_relative_path(chunk_filename: &str, asset_filename: &str) -> String {
  let chunk_dir = Path::new(chunk_filename).parent().unwrap_or(Path::new(""));

  relative_path_as_js_specifier(asset_filename, chunk_dir)
}
