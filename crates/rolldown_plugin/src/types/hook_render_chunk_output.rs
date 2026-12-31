use string_wizard::{Hires, MagicString, SourceMapOptions};

use crate::HookTransformOutputMap;

#[derive(Debug)]
pub struct HookRenderChunkOutput {
  pub code: String,
  /// The sourcemap for the rendered chunk. Reuses [`HookTransformOutputMap`] so
  /// `renderChunk` can distinguish `map: null` (opt-out) from an omitted `map`
  /// (possibly broken sourcemap), mirroring Rollup.
  pub map: HookTransformOutputMap,
}

impl HookRenderChunkOutput {
  /// Materializes `code` and, when `map` is [`HookTransformOutputMap::Omitted`] and
  /// `sourcemap_enabled` is true, generates an intermediate sourcemap without duplicating
  /// `sourcesContent`, then drops `magic_string`.
  pub fn from_magic_string(
    mut magic_string: MagicString<'_>,
    map: HookTransformOutputMap,
    sourcemap_enabled: bool,
  ) -> Self {
    let code = magic_string.to_string();
    let map = match map {
      HookTransformOutputMap::Omitted => {
        HookTransformOutputMap::from_if_enabled(sourcemap_enabled, || {
          // Rolldown composes this map with the chunk's map and with later steps such as
          // minification. Keep word boundaries by default unless the instance set `hires`.
          let hires = magic_string.hires().unwrap_or(Hires::Boundary);
          magic_string.source_map_without_content(SourceMapOptions { hires, ..Default::default() })
        })
      }
      explicit => explicit,
    };
    drop(magic_string);
    Self { code, map }
  }
}

#[cfg(test)]
mod tests {
  use rolldown_sourcemap::{SourceMap, SourceMapBuilder, collapse_sourcemaps};
  use string_wizard::{Hires, MagicString, MagicStringOptions, SourceMapOptions};

  use super::HookRenderChunkOutput;
  use crate::HookTransformOutputMap;

  #[test]
  fn direct_magic_string_map_collapses_identically_to_vlq_round_trip() {
    let chunk_source = "const alpha = parseFloat('1.5');\nconst beta = isNaN(alpha);\n";

    let mut base_builder = SourceMapBuilder::default();
    let src_id = base_builder.set_source_and_content("main.js", chunk_source);
    base_builder.add_token(0, 0, 0, 0, Some(src_id), None);
    base_builder.add_token(0, 14, 0, 14, Some(src_id), None);
    base_builder.add_token(1, 0, 1, 0, Some(src_id), None);
    base_builder.add_token(1, 13, 1, 13, Some(src_id), None);
    let base_map = base_builder.into_owned_sourcemap().into_inner();

    for hires in [None, Some(Hires::False), Some(Hires::True), Some(Hires::Boundary)] {
      let mut ms_direct = MagicString::with_options(
        chunk_source.to_string(),
        MagicStringOptions { hires, ..Default::default() },
      );
      ms_direct.prepend("/* banner */\n");
      ms_direct.append_left(14, "/* mid */").unwrap();
      ms_direct.append("\n// footer\n");

      let mut ms_legacy = ms_direct.clone();
      let legacy_hires = ms_legacy.hires().unwrap_or(Hires::Boundary);
      let (legacy_sm, generated_lines) =
        ms_legacy.source_map_with_generated_line_count(SourceMapOptions {
          hires: legacy_hires,
          ..Default::default()
        });
      let mut legacy_json = legacy_sm.to_json();
      let mut tokens = legacy_sm.get_tokens();
      let encoded_lines =
        tokens.nth(tokens.len().saturating_sub(1)).map_or(1, |t| t.get_dst_line() as usize + 1);
      legacy_json.mappings.extend(std::iter::repeat_n(';', generated_lines - encoded_lines));
      let legacy_round_tripped = SourceMap::from_json(legacy_json).unwrap();

      let out =
        HookRenderChunkOutput::from_magic_string(ms_direct, HookTransformOutputMap::Omitted, true);

      assert_eq!(out.code, ms_legacy.to_string());
      let direct_map = out.map.into_sourcemap().expect("sourcemap should be generated");
      assert_eq!(direct_map.get_source_contents().count(), 0);

      let collapsed_direct = collapse_sourcemaps(&[&base_map, &direct_map]);
      let collapsed_legacy = collapse_sourcemaps(&[&base_map, &legacy_round_tripped]);
      assert_eq!(collapsed_direct.to_json_string(), collapsed_legacy.to_json_string());
    }
  }

  #[test]
  fn magic_string_respects_sourcemap_disabled_and_explicit_null() {
    let mut ms = MagicString::new("const x = 1;");
    ms.prepend("// header\n");

    let out_disabled =
      HookRenderChunkOutput::from_magic_string(ms.clone(), HookTransformOutputMap::Omitted, false);
    assert_eq!(out_disabled.code, "// header\nconst x = 1;");
    assert!(matches!(out_disabled.map, HookTransformOutputMap::Null));

    let out_null = HookRenderChunkOutput::from_magic_string(ms, HookTransformOutputMap::Null, true);
    assert_eq!(out_null.code, "// header\nconst x = 1;");
    assert!(matches!(out_null.map, HookTransformOutputMap::Null));
  }
}
