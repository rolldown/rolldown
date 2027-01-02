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
  /// `sourcesContent`.
  pub fn from_magic_string(
    mut magic_string: MagicString<'_>,
    map: HookTransformOutputMap,
    sourcemap_enabled: bool,
  ) -> Self {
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
    Self { code: magic_string.to_string(), map }
  }
}

#[cfg(test)]
mod tests {
  use string_wizard::{Hires, MagicString, MagicStringOptions, SourceMapOptions};

  use super::HookRenderChunkOutput;
  use crate::HookTransformOutputMap;

  #[test]
  fn from_magic_string_generates_contentless_map_with_expected_hires() {
    let chunk_source = "const alpha = parseFloat('1.5');\nconst beta = isNaN(alpha);\n";

    for hires in [None, Some(Hires::False), Some(Hires::True), Some(Hires::Boundary)] {
      let mut ms = MagicString::with_options(
        chunk_source.to_string(),
        MagicStringOptions { hires, ..Default::default() },
      );
      ms.prepend("/* banner */\n");
      ms.append_left(14, "/* mid */").unwrap();
      ms.append("\n// footer\n");

      let mut expected_ms = ms.clone();
      let expected_map = expected_ms.source_map(SourceMapOptions {
        hires: hires.unwrap_or(Hires::Boundary),
        ..Default::default()
      });

      let out = HookRenderChunkOutput::from_magic_string(ms, HookTransformOutputMap::Omitted, true);
      assert_eq!(out.code, expected_ms.to_string());
      let direct_map = out.map.into_sourcemap().expect("sourcemap should be generated");
      assert_eq!(direct_map.get_source_contents().count(), 0);
      assert_eq!(
        direct_map.get_tokens().collect::<Vec<_>>(),
        expected_map.get_tokens().collect::<Vec<_>>(),
      );
    }
  }

  #[test]
  fn from_magic_string_respects_sourcemap_disabled_and_explicit_null() {
    let mut ms = MagicString::new("const x = 1;");
    ms.prepend("// header\n");

    for (input_map, sourcemap_enabled) in
      [(HookTransformOutputMap::Omitted, false), (HookTransformOutputMap::Null, true)]
    {
      let out = HookRenderChunkOutput::from_magic_string(ms.clone(), input_map, sourcemap_enabled);
      assert_eq!(out.code, "// header\nconst x = 1;");
      assert!(matches!(out.map, HookTransformOutputMap::Null));
    }
  }
}
