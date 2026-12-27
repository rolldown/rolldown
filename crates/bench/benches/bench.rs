// `--features system_allocator` sets no global allocator, so the benches use the system one:
// Seabed's memory tool (Valgrind DHAT) sees only `malloc`, not a statically linked mimalloc.
#[cfg(not(any(feature = "tracking_allocator", feature = "system_allocator")))]
#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

// `--features tracking_allocator` benches the counting wrapper that
// `rolldown_binding` installs behind its own `tracking_allocator` feature.
#[cfg(all(feature = "tracking_allocator", not(feature = "system_allocator")))]
#[global_allocator]
static ALLOC: rolldown_tracking_allocator::TrackingAllocator =
  rolldown_tracking_allocator::TrackingAllocator;

use std::fmt::Write as _;

use bench::{BenchMode, DeriveOptions, bench_preset, rome_ts_preset, run_bench_group};
use criterion::{BatchSize, Criterion, black_box, criterion_group, criterion_main};
use oxc::{
  allocator::Allocator,
  codegen::{Codegen, CodegenOptions, CodegenReturn},
  minifier::{Minifier, MinifierOptions},
  parser::Parser,
  span::SourceType,
};
use rolldown::{BundlerOptions, ModuleType};
use rolldown_sourcemap::{
  SourceJoiner, SourceMap, SourceMapBuilder, SourceMapSource, collapse_sourcemaps,
  collapse_sourcemaps_traced, collapse_two_sourcemaps_owned,
};
use rustc_hash::FxHashMap;

fn items() -> Vec<(&'static str, BundlerOptions)> {
  vec![
    ("threejs", bench_preset("threejs", "tmp/bench/three", "entry.js")),
    ("threejs-sourcemap", {
      let mut opts = bench_preset("threejs", "tmp/bench/three", "entry.js");
      opts.sourcemap = Some(rolldown::SourceMapType::File);
      opts
    }),
    ("rome_ts", rome_ts_preset()),
    ("multi-duplicated-top-level-symbol", {
      let mut opts = bench_preset(
        "multi_duplicated_symbol",
        "tmp/bench/rolldown-benchcases/packages/multi-duplicated-symbols",
        "index.jsx",
      );
      opts.module_types = Some(FxHashMap::from_iter([("css".to_string(), ModuleType::Empty)]));
      opts
    }),
  ]
}

fn criterion_benchmark(c: &mut Criterion) {
  let derive_options = DeriveOptions { sourcemap: false, minify: false };
  run_bench_group(c, "bundle", BenchMode::Bundle, &derive_options, items());
}

// ===========================================================================
// rolldown_sourcemap micro-benchmarks
//
// These isolate the per-chunk sourcemap machinery — `SourceJoiner::join`
// (chunk assembly + sourcemap merge) and `collapse_sourcemaps` (the
// minify / transform chains) — which run on the codegen hot path of every
// build, so a regression there surfaces as its own Seabed delta instead of
// being diluted inside the end-to-end bundle numbers.
//
// Inputs are REAL sourcemaps produced by oxc codegen (irregular tokens, real
// names, `sourcesContent`, non-identity mappings), generated once outside the
// timed loop — so each case exercises the full machinery on realistic data
// while the measured region stays inside rolldown_sourcemap.
// ===========================================================================

/// A standalone, valid ES module whose body size varies with `index`. A chunk
/// built from many of them gets the irregular token/name distribution of a real
/// app chunk: shared imports (`sharedHelper`/`transform`/`validate`) plus
/// per-module unique identifiers exercise real name/source dedup pressure.
fn module_source(index: u32) -> String {
  let mut steps = String::new();
  for j in 0..=(index % 5) {
    let _ = writeln!(steps, "const step_{j} = items.filter((item) => item.weight > {j}).length;");
  }
  // Indentation is irrelevant — oxc parses this and re-emits its own formatting.
  format!(
    "import {{ sharedHelper, transform, validate }} from \"./shared\";\n\
     export function process_{index}(input, config) {{\n\
     const items = input.values.map((value) => transform(value, config.scale));\n\
     {steps}\
     const total = items.reduce((sum, item) => sum + item.weight, 0);\n\
     if (total > config.threshold) {{\n\
     return {{ ok: true, items, total, label: \"module_{index}\" }};\n\
     }}\n\
     return sharedHelper(validate(items), total);\n\
     }}\n\
     export const META_{index} = {{ id: {index}, name: \"process_{index}\", enabled: true }};\n"
  )
}

/// A single larger module with `funcs` exported functions — the input program
/// for the collapse-chain cases (one big map rather than many small ones).
fn program_source(funcs: u32) -> String {
  let mut body = String::new();
  for i in 0..funcs {
    let _ = writeln!(body, "export function fn_{i}(input) {{");
    let _ = writeln!(body, "const mapped = input.map((value) => transform(value, {i}));");
    let _ = writeln!(body, "return sharedHelper(mapped.filter((item) => item.weight > {i}));");
    let _ = writeln!(body, "}}");
  }
  format!("import {{ sharedHelper, transform }} from \"./shared\";\n{body}")
}

/// Parse `source` and run it through oxc codegen, returning the generated code
/// and its (real) sourcemap. `minify` toggles compact output, so chaining calls
/// produces a realistic non-identity remap for `collapse_sourcemaps`.
fn codegen_map(source: &str, path: &str, minify: bool) -> (String, SourceMap) {
  let allocator = Allocator::default();
  let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
  let CodegenReturn { code, map, .. } = Codegen::new()
    .with_options(CodegenOptions {
      minify,
      source_map_path: Some(path.into()),
      ..CodegenOptions::default()
    })
    .build(&parsed.program);
  (code, map.expect("codegen should emit a source map").into_owned())
}

/// A `SourceJoiner` for a realistic chunk: a `prepend_source` banner,
/// `module_count` modules each carrying a real per-module sourcemap, and a plain
/// `append_source` footer. The banner uses `prepend_source` (the production
/// banner/hashbang path) and the plain banner/footer exercise the plain↔map
/// line-offset tracking `join` does in production.
fn build_chunk_joiner(module_count: u32) -> SourceJoiner<'static> {
  let mut joiner = SourceJoiner::default();
  joiner.prepend_source("/*! bundled with rolldown */\n".to_string());
  for index in 0..module_count {
    let (code, map) = codegen_map(&module_source(index), &format!("src/module_{index}.js"), false);
    // Production (`render_ecma_module.rs`) wraps module sources with
    // `with_pre_compute_sourcemap_data(true)` so `join` reads a cached line
    // count instead of re-scanning each body — mirror it.
    joiner.append_source(SourceMapSource::new(code, map).with_pre_compute_sourcemap_data(true));
  }
  joiner.append_source("\n//# sourceMappingURL=chunk.js.map\n".to_string());
  joiner
}

/// A `SourceJoiner` of plain (map-less) module sources — the `enable_sourcemap`
/// == false fast path (`output.sourcemap` unset, the most common production
/// build), where `join` skips `ConcatSourceMapBuilder` entirely.
fn build_plain_joiner(module_count: u32) -> SourceJoiner<'static> {
  let mut joiner = SourceJoiner::default();
  for index in 0..module_count {
    // No map needed on this path, so skip codegen and feed the raw module text.
    joiner.append_source(module_source(index));
  }
  joiner
}

/// Parse `source`, minify/mangle it with oxc, and emit a sourcemap containing
/// real identifier `names`.
fn minified_codegen_map(source: &str, path: &str) -> (String, SourceMap) {
  let allocator = Allocator::default();
  let mut parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
  let min_ret = Minifier::new(MinifierOptions::default()).minify(&allocator, &mut parsed.program);
  let CodegenReturn { code, map, .. } = Codegen::new()
    .with_options(CodegenOptions {
      minify: true,
      source_map_path: Some(path.into()),
      ..CodegenOptions::default()
    })
    .with_scoping(min_ret.scoping)
    .build(&parsed.program);
  (code, map.expect("codegen should emit a source map").into_owned())
}

/// Like [`build_chunk_joiner`], but each module carries real mangled identifier
/// `names`, exercising cross-module `names` deduplication in `SourceJoiner`.
fn build_named_chunk_joiner(module_count: u32) -> SourceJoiner<'static> {
  let mut joiner = SourceJoiner::default();
  joiner.prepend_source("/*! bundled with rolldown */\n".to_string());
  for index in 0..module_count {
    let (code, map) =
      minified_codegen_map(&module_source(index), &format!("src/module_{index}.js"));
    joiner.append_source(SourceMapSource::new(code, map).with_pre_compute_sourcemap_data(true));
  }
  joiner.append_source("\n//# sourceMappingURL=chunk.js.map\n".to_string());
  joiner
}

/// Attaches a mix of shared, unique, and unreferenced names to `base_map` so
/// `collapse_two_sourcemaps_owned` exercises both-map name tracking, pruning,
/// and cross-map deduplication against a real minified second map.
fn add_origin_names(base_map: &SourceMap) -> SourceMap {
  let unused_names: Vec<String> = (0..1000).map(|i| format!("unused_origin_sym_{i}")).collect();
  let mut builder = SourceMapBuilder::default();
  let source = base_map.get_source(0).unwrap_or("chunk.js");
  let content = base_map.get_source_content(0).unwrap_or("");
  builder.set_source_and_content(source, content);
  let shared_names = ["input", "mapped", "value", "item", "sharedHelper", "transform"];
  let shared_ids: Vec<u32> = shared_names.iter().map(|n| builder.add_name(n)).collect();
  for name in &unused_names {
    builder.add_name(name);
  }
  for (idx, token) in base_map.get_tokens().enumerate() {
    let name_id = (idx % 3 == 0).then(|| shared_ids[idx % shared_ids.len()]);
    builder.add_token(
      token.get_dst_line(),
      token.get_dst_col(),
      token.get_src_line(),
      token.get_src_col(),
      token.get_source_id(),
      name_id,
    );
  }
  builder.into_sourcemap().into_owned()
}

/// Scale of a large, messy real-world chunk (a "shit-mountain" / 屎山 bundle), so
/// the benches reflect the cost on the kind of target users actually throw at the
/// bundler and a size-dependent regression shows up.
const BIG_CHUNK: u32 = 2000;

fn sourcemap_benches(c: &mut Criterion) {
  let mut group = c.benchmark_group("sourcemap");

  // `join` takes `&mut self`, so it's rebuilt per iteration in the (excluded) setup; `iter_batched_ref` drops the joiner outside the measured window, so each iteration times just the chunk assembly + sourcemap merge, not the ~2000-source teardown.

  // With sourcemaps: a large (shit-mountain-scale) chunk of mapped modules +
  // banner/footer — drives `ConcatSourceMapBuilder` (token buffer + dedup + line offsets).
  group.bench_function("join_with_sourcemap", |b| {
    b.iter_batched_ref(
      || build_chunk_joiner(BIG_CHUNK),
      |chunk| black_box(chunk.join()),
      BatchSize::SmallInput,
    );
  });

  // With sourcemaps and real mangled identifier `names` across modules.
  group.bench_function("join_with_sourcemap_names", |b| {
    b.iter_batched_ref(
      || build_named_chunk_joiner(BIG_CHUNK),
      |chunk| black_box(chunk.join()),
      BatchSize::SmallInput,
    );
  });

  // Without sourcemaps: the same module bodies as plain sources — the
  // `enable_sourcemap == false` fast path that skips the builder entirely (the
  // most common production build, `output.sourcemap` unset).
  group.bench_function("join_no_sourcemap", |b| {
    b.iter_batched_ref(
      || build_plain_joiner(BIG_CHUNK),
      |chunk| black_box(chunk.join()),
      BatchSize::SmallInput,
    );
  });

  // `collapse_sourcemaps` — the module-transform (`render_chunks.rs`) and
  // post-minification (`minify_chunks.rs`) chains: a real oxc chain
  // (pretty -> minify -> pretty, 3 links) over a large program so the per-token
  // remap loop dominates.
  let program = program_source(BIG_CHUNK);
  let (pretty_code, pretty_map) = codegen_map(&program, "chunk.js", false);
  let (minified_code, minified_map) = codegen_map(&pretty_code, "chunk.js", true);
  let (_repretty_code, repretty_map) = codegen_map(&minified_code, "chunk.js", false);
  group.bench_function("collapse_codegen_chain", |b| {
    b.iter(|| black_box(collapse_sourcemaps(&[&pretty_map, &minified_map, &repretty_map])));
  });

  // `collapse_sourcemaps_traced` with a leading unmapped line (e.g. a plain
  // chunk prelude prepended before another codegen pass): the first tokens miss
  // in the earlier map, sending the remaining ~52k tokens through the unmapped
  // remap path rather than any fully-mapped fast path.
  let mut prelude_joiner = SourceJoiner::default();
  prelude_joiner.prepend_source("const __prelude = 0;\n".to_string());
  let pretty_code_for_minify = pretty_code.clone();
  prelude_joiner.append_source(
    SourceMapSource::new(pretty_code, pretty_map.clone()).with_pre_compute_sourcemap_data(true),
  );
  let (prelude_code, prelude_map) = prelude_joiner.join();
  let prelude_map = prelude_map.expect("joiner with mapped source should emit a source map");
  let (_prelude_out_code, prelude_out_map) = codegen_map(&prelude_code, "chunk.js", false);
  group.bench_function("collapse_codegen_chain_unmapped", |b| {
    b.iter(|| black_box(collapse_sourcemaps_traced(&[&prelude_map, &prelude_out_map])));
  });

  // `collapse_two_sourcemaps_owned` with named identifiers in both maps (mirrors
  // `minify_chunks` collapsing a joined chunk map with an oxc minified map).
  let named_origin_map = add_origin_names(&pretty_map);
  let (_mangled_code, named_second_map) = minified_codegen_map(&pretty_code_for_minify, "chunk.js");
  group.bench_function("collapse_two_owned_names", |b| {
    b.iter_batched(
      || (named_origin_map.clone(), named_second_map.clone()),
      |(origin_map, second_map)| black_box(collapse_two_sourcemaps_owned(origin_map, second_map)),
      BatchSize::SmallInput,
    );
  });

  group.finish();
}

criterion_group!(benches, criterion_benchmark, sourcemap_benches);
criterion_main!(benches);
