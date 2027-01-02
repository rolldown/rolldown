use oxc_sourcemap::SourcemapVisualizer;
use string_wizard::{Hires, MagicString, ReplaceOptions, SourceMapOptions, UpdateOptions};

#[test]
fn basic() {
  let input = "<div>\n  hello, world\n</div>";
  let mut s = MagicString::new(input);
  let update_options = UpdateOptions { keep_original: true, ..Default::default() };
  s.update_with(1, 2, "v", update_options.clone())
    .unwrap()
    .update_with(3, 4, "d", update_options.clone())
    .unwrap()
    .update_with((input.len() - 4) as u32, (input.len() - 1) as u32, "h1", update_options)
    .unwrap();

  let sm = s.source_map(SourceMapOptions { include_content: true, ..Default::default() });
  insta::assert_snapshot!("basic1", sm.to_json_string());

  s.prepend("import React from 'react';\n");
  let sm = s.source_map(SourceMapOptions { include_content: true, ..Default::default() });
  insta::assert_snapshot!("basic2", sm.to_json_string());

  let sm = s.source_map(SourceMapOptions {
    include_content: true,
    hires: Hires::True,
    ..Default::default()
  });
  insta::assert_snapshot!("basic3", sm.to_json_string());
}

#[test]
fn test_hires() {
  let code = r#"
function test() {
  console.log("foo")
  console.error("bar")
}
"#;
  let mut s = MagicString::new(code);

  s.replace_with("foo", "hello", ReplaceOptions::default()).unwrap();
  s.replace_with("bar", "world", ReplaceOptions::default()).unwrap();
  let output = s.to_string();
  assert_eq!(
    s.to_string(),
    r#"
function test() {
  console.log("hello")
  console.error("world")
}
"#
  );

  fn visualize(s: &mut MagicString, hires: Hires, output: &str) -> String {
    let sourcemap = s.source_map(SourceMapOptions { hires, ..Default::default() });
    let visualizer = SourcemapVisualizer::new(output, &sourcemap);
    visualizer.get_text()
  }

  insta::assert_snapshot!("hires_false", visualize(&mut s, Hires::False, &output));
  insta::assert_snapshot!("hires_true", visualize(&mut s, Hires::True, &output));
  insta::assert_snapshot!("hires_boundary", visualize(&mut s, Hires::Boundary, &output));
}

#[test]
fn hires_boundary_maps_word_at_start_of_next_line() {
  // The first line ends with a word char and the second starts with one.
  let mut s = MagicString::new("const a = 1\nconst b = 2");
  let sm = s.source_map(SourceMapOptions { hires: Hires::Boundary, ..Default::default() });
  assert!(
    sm.get_tokens().any(|t| t.get_dst_line() == 1
      && t.get_dst_col() == 0
      && t.get_src_line() == 1
      && t.get_src_col() == 0),
    "the word starting the line after a word-ending line lost its source mapping"
  );
}

#[test]
fn ascii_alphanumeric_matches_unicode_definition() {
  for b in 0u8..128 {
    assert_eq!(b.is_ascii_alphanumeric(), (b as char).is_alphanumeric());
  }
}

#[test]
fn sourcemap_edge_cases_and_relocate_parity() {
  let cases = [
    "",
    "\n\n\n",
    "foo_bar123\r\nbaz_0 + (x)\n",
    "\u{FEFF}const\u{00A0}x\u{3000}= 'café🚀中文_αβ123';\nreturn x;\n",
    "a\n💣ß\nfoo_bar\nbaz",
  ];
  for &src in &cases {
    for hires in [Hires::False, Hires::Boundary, Hires::True] {
      let mut ms = MagicString::new(src);
      ms.prepend("/*intro*/\n");
      ms.append("\n/*outro*/");
      let (sm, line_count) = ms.source_map_with_generated_line_count(SourceMapOptions {
        include_content: true,
        source: "edge.js".into(),
        hires,
      });
      assert_eq!(sm.get_source(0), Some("edge.js"));
      assert_eq!(sm.get_source_content(0), Some(src));
      assert_eq!(line_count, ms.to_string().matches('\n').count() + 1);
    }
  }

  // Relocated + multi-line edits + stored names + UTF-8 surrogate pairs + sourcemap_locations.
  let src = "const α = '🚀';\nfunction helper(a, b) {\n  return a + b;\n}\nexport const z = helper(1, 2);\n";
  let mut ms = MagicString::new(src);
  let helper_pos = src.find("helper").unwrap() as u32;
  ms.update_with(
    helper_pos,
    helper_pos + 6,
    "renamed\n_helper",
    UpdateOptions { keep_original: true, ..Default::default() },
  )
  .unwrap();
  let line1_end = (src.find('\n').unwrap() + 1) as u32;
  ms.relocate(0, line1_end, src.len() as u32).unwrap();
  ms.add_sourcemap_location(0);
  ms.add_sourcemap_location(12);
  ms.add_sourcemap_location(40);
  for hires in [Hires::False, Hires::Boundary, Hires::True] {
    let (sm, line_count) = ms.source_map_with_generated_line_count(SourceMapOptions {
      include_content: true,
      source: "reloc.js".into(),
      hires,
    });
    assert_eq!(sm.get_names().collect::<Vec<_>>(), vec!["helper"]);
    assert_eq!(line_count, ms.to_string().matches('\n').count() + 1);
    assert!(sm.get_tokens().count() > 0);
  }
}

#[test]
fn randomized_sourcemap_matches_naive_char_reference() {
  fn next_u64(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
  }

  fn naive_tokens_for_unescaped(
    source: &str,
    hires: Hires,
    locs: &[u32],
    intro: &str,
    edits: &[(u32, u32, &str, bool)],
  ) -> Vec<(u32, u32, u32, u32, Option<u32>)> {
    let mut line_starts = vec![0u32];
    let mut u16_off = 0u32;
    for ch in source.chars() {
      u16_off += ch.len_utf16() as u32;
      if ch == '\n' {
        line_starts.push(u16_off);
      }
    }
    let locate = |u16_idx: u32| -> (u32, u32) {
      let line = line_starts.partition_point(|&s| s <= u16_idx) - 1;
      (line as u32, u16_idx - line_starts[line])
    };
    let mut gl = 0u32;
    let mut gc = 0u32;
    for ch in intro.chars() {
      if ch == '\n' {
        gl += 1;
        gc = 0;
      } else {
        gc += ch.len_utf16() as u32;
      }
    }
    let mut out = Vec::new();
    let mut cur_byte = 0u32;
    let mut cur_u16 = 0u32;
    let mut sorted_locs = locs.to_vec();
    sorted_locs.sort_unstable();
    sorted_locs.dedup();
    let mut stored: Vec<&str> = Vec::new();
    for &(s, e, _, keep) in edits {
      if keep {
        let name = &source[s as usize..e as usize];
        if !stored.contains(&name) {
          stored.push(name);
        }
      }
    }
    let emit_orig = |seg: &str,
                     start_u16: u32,
                     gl: &mut u32,
                     gc: &mut u32,
                     out: &mut Vec<(u32, u32, u32, u32, Option<u32>)>| {
      let (mut sl, mut sc) = locate(start_u16);
      let mut src_i = start_u16;
      let mut loc_iter = sorted_locs.iter().copied().skip_while(|&x| x < start_u16).peekable();
      let mut new_line = true;
      let mut in_word = false;
      for ch in seg.chars() {
        let cu = ch.len_utf16() as u32;
        if ch == '\n' {
          if matches!(hires, Hires::False) && !sorted_locs.is_empty() {
            loc_iter.next_if_eq(&src_i);
          }
          sl += 1;
          sc = 0;
          *gl += 1;
          *gc = 0;
          new_line = true;
          in_word = false;
        } else {
          if new_line || !matches!(hires, Hires::False) {
            match hires {
              Hires::Boundary => {
                if ch.is_alphanumeric() || ch == '_' {
                  if !in_word {
                    out.push((*gl, *gc, sl, sc, None));
                    in_word = true;
                  }
                } else {
                  out.push((*gl, *gc, sl, sc, None));
                  in_word = false;
                }
              }
              Hires::False | Hires::True => out.push((*gl, *gc, sl, sc, None)),
            }
          }
          if matches!(hires, Hires::False) && !sorted_locs.is_empty() {
            while let Some(idx) = loc_iter.next_if(|&i| i < src_i + cu) {
              if !new_line || idx != src_i {
                let d = idx - src_i;
                out.push((*gl, *gc + d, sl, sc + d, None));
              }
            }
          }
          sc += cu;
          *gc += cu;
          new_line = false;
        }
        src_i += cu;
      }
    };
    for &(s, e, repl, keep) in edits {
      if s > cur_byte {
        let seg = &source[cur_byte as usize..s as usize];
        emit_orig(seg, cur_u16, &mut gl, &mut gc, &mut out);
        cur_u16 += seg.encode_utf16().count() as u32;
      }
      let (sl, sc) = locate(cur_u16);
      let nid = keep
        .then(|| stored.iter().position(|&n| n == &source[s as usize..e as usize]).unwrap() as u32);
      for line in repl.split_inclusive('\n') {
        out.push((gl, gc, sl, sc, nid));
        if line.ends_with('\n') {
          gl += 1;
          gc = 0;
        } else {
          gc += line.encode_utf16().count() as u32;
        }
      }
      cur_u16 += source[s as usize..e as usize].encode_utf16().count() as u32;
      cur_byte = e;
    }
    if (cur_byte as usize) < source.len() {
      let seg = &source[cur_byte as usize..];
      emit_orig(seg, cur_u16, &mut gl, &mut gc, &mut out);
    }
    out
  }

  let alphabet_ascii = ["a", "Z", "0", "_", " ", "+", "\n", "\r\n", "(", ")", "foo_1", ";"];
  let alphabet_utf8 = ["a", "_", " ", "\n", "ß", "中", "🚀", "é", "\u{00A0}", "(", "x9"];
  let repls = ["", "X", "a\nb", "🚀\n_z", "multi\nline\n"];
  let mut rng = 0x5EED_CAFE_1234_5678u64;

  for case in 0..300 {
    let alpha = if case % 3 == 0 { &alphabet_utf8[..] } else { &alphabet_ascii[..] };
    let mut src = String::new();
    let pieces = 5 + (next_u64(&mut rng) % 35) as usize;
    for _ in 0..pieces {
      src.push_str(alpha[(next_u64(&mut rng) as usize) % alpha.len()]);
    }
    let char_bounds: Vec<u32> =
      src.char_indices().map(|(i, _)| i as u32).chain([src.len() as u32]).collect();
    let num_edits = (next_u64(&mut rng) % 5) as usize;
    let mut edits: Vec<(u32, u32, &str, bool)> = Vec::new();
    let mut min_idx = 0usize;
    for _ in 0..num_edits {
      if min_idx + 2 >= char_bounds.len() {
        break;
      }
      let span_left = char_bounds.len() - 1 - min_idx;
      let s_i = min_idx + (next_u64(&mut rng) as usize) % span_left;
      let e_i = s_i + 1 + (next_u64(&mut rng) as usize) % (char_bounds.len() - 1 - s_i);
      let repl = repls[(next_u64(&mut rng) as usize) % repls.len()];
      let keep = (next_u64(&mut rng) & 1) == 1;
      edits.push((char_bounds[s_i], char_bounds[e_i], repl, keep));
      min_idx = e_i;
    }
    let intro = if case % 2 == 0 { "/*hdr*/\n" } else { "" };
    let u16_total = src.encode_utf16().count() as u32;
    let mut locs = Vec::new();
    if u16_total > 0 && case % 2 == 1 {
      for _ in 0..6 {
        locs.push((next_u64(&mut rng) as u32) % u16_total);
      }
    }

    for hires in [Hires::False, Hires::Boundary, Hires::True] {
      let mut ms = MagicString::new(src.as_str());
      if !intro.is_empty() {
        ms.prepend(intro);
      }
      for &(s, e, repl, keep) in &edits {
        ms.update_with(s, e, repl, UpdateOptions { keep_original: keep, ..Default::default() })
          .unwrap();
      }
      for &l in &locs {
        ms.add_sourcemap_location(l);
      }
      let sm = ms.source_map(SourceMapOptions { hires, ..Default::default() });
      let got: Vec<_> = sm
        .get_tokens()
        .map(|t| {
          (t.get_dst_line(), t.get_dst_col(), t.get_src_line(), t.get_src_col(), t.get_name_id())
        })
        .collect();
      let expected = naive_tokens_for_unescaped(&src, hires, &locs, intro, &edits);
      assert_eq!(
        got, expected,
        "mismatch on case={case} hires={hires:?} src={src:?} edits={edits:?} locs={locs:?}"
      );
    }
  }
}
