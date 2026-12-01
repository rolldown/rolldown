//! A chunk whose unminified render provably fails every `renderChunk` filter is minified before
//! its hooks and skips them. The oracle is a build without minification, where every hook sees
//! the unminified render: a filtered hook must run on exactly the same chunks.
//! See internal-docs/chunk-ast-minify/implementation.md ("Routing by hook filters").

use std::{
  borrow::Cow,
  collections::BTreeSet,
  path::Path,
  sync::{Arc, Mutex},
};

use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::{
  InlineConstOption, OptimizationOption, Output, OutputFormat, RawMinifyOptions,
};
use rolldown_plugin::{
  HookRenderChunkArgs, HookRenderChunkReturn, HookUsage, Plugin, PluginContext,
};
use rolldown_utils::{
  filter_expression::{FilterExpr, FilterExprKind, filter_exprs_interpreter},
  pattern_filter::StringOrRegex,
};

#[derive(Default)]
struct Calls {
  /// Chunks whose hook was called.
  invoked: BTreeSet<String>,
  /// Chunks on which the filter matched, so the hook body ran.
  ran: BTreeSet<String>,
}

struct Filtered {
  filter: Vec<FilterExprKind>,
  calls: Arc<Mutex<Calls>>,
}

impl std::fmt::Debug for Filtered {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str("Filtered")
  }
}

impl Plugin for Filtered {
  fn name(&self) -> Cow<'static, str> {
    "filtered-render-chunk".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::RenderChunk
  }

  fn render_chunk_filter(&self) -> Option<&[FilterExprKind]> {
    Some(&self.filter)
  }

  async fn render_chunk(
    &self,
    ctx: &PluginContext,
    args: &HookRenderChunkArgs<'_>,
  ) -> HookRenderChunkReturn {
    let name = args.chunk.name.to_string();
    let mut calls = self.calls.lock().unwrap();
    calls.invoked.insert(name.clone());
    let cwd = ctx.cwd().to_string_lossy();
    if filter_exprs_interpreter(&self.filter, None, Some(args.code.as_str()), None, None, &cwd) {
      calls.ran.insert(name);
    }
    Ok(None)
  }
}

fn code(pattern: &str) -> FilterExpr {
  FilterExpr::Code(StringOrRegex::String(pattern.into()))
}

fn regex(pattern: &str, flags: &str) -> FilterExpr {
  FilterExpr::Code(StringOrRegex::new(pattern.into(), Some(&flags.into())).unwrap())
}

async fn build(
  filter: Option<Vec<FilterExprKind>>,
  minify: bool,
) -> (Calls, Vec<(String, String)>) {
  let calls = Arc::new(Mutex::new(Calls::default()));
  let plugins = filter
    .map(|filter| Plugin::new_shared(Filtered { filter, calls: Arc::clone(&calls) }))
    .into_iter()
    .collect();
  let output = Bundler::with_plugins(
    BundlerOptions {
      cwd: Some(
        Path::new(env!("CARGO_MANIFEST_DIR"))
          .join("tests/rolldown/topics/chunk_ast_dce/hook_filters"),
      ),
      input: Some(vec![
        InputItem { name: Some("a".into()), import: "./a.js".into() },
        InputItem { name: Some("b".into()), import: "./b.js".into() },
      ]),
      format: Some(OutputFormat::Esm),
      define: Some(
        std::iter::once(("__DEFINED__".to_string(), "'DEFINE_VALUE_MARK'".to_string())).collect(),
      ),
      optimization: Some(OptimizationOption {
        inline_const: Some(InlineConstOption::Bool(true)),
        ..Default::default()
      }),
      minify: Some(RawMinifyOptions::Bool(minify)),
      ..Default::default()
    },
    plugins,
  )
  .unwrap()
  .generate()
  .await
  .unwrap();
  let mut chunks = output
    .assets
    .iter()
    .filter_map(|asset| match asset {
      Output::Chunk(chunk) => Some((chunk.filename.to_string(), chunk.code.clone())),
      Output::Asset(_) => None,
    })
    .collect::<Vec<_>>();
  chunks.sort();
  let calls = std::mem::take(&mut *calls.lock().unwrap());
  (calls, chunks)
}

/// Runs `filter` with and without minification; returns the chunks it ran on and the chunks
/// whose hook was invoked with minification.
async fn check(filter: Vec<FilterExpr>) -> (BTreeSet<String>, BTreeSet<String>) {
  check_kinds(filter.into_iter().map(FilterExprKind::Include).collect()).await
}

async fn check_kinds(filter: Vec<FilterExprKind>) -> (BTreeSet<String>, BTreeSet<String>) {
  let description = format!("{filter:?}");
  let (unminified, _) = build(Some(clone_filter(&filter)), false).await;
  let (minified, chunks) = build(Some(filter), true).await;
  assert_eq!(
    minified.ran, unminified.ran,
    "{description}: ran on other chunks than the unminified render"
  );
  // Skipping hooks that return `None` leaves the output as without the plugin.
  let (_, without_plugin) = build(None, true).await;
  assert_eq!(chunks, without_plugin, "{description}");
  (minified.ran, minified.invoked)
}

fn clone_filter(filter: &[FilterExprKind]) -> Vec<FilterExprKind> {
  // `FilterExpr` is not `Clone`; rebuild it from its debug form's leaves used in this file.
  filter
    .iter()
    .map(|kind| match kind {
      FilterExprKind::Include(expr) => FilterExprKind::Include(clone_expr(expr)),
      FilterExprKind::Exclude(expr) => FilterExprKind::Exclude(clone_expr(expr)),
    })
    .collect()
}

fn clone_expr(expr: &FilterExpr) -> FilterExpr {
  match expr {
    FilterExpr::Or(args) => FilterExpr::Or(args.iter().map(clone_expr).collect()),
    FilterExpr::And(args) => FilterExpr::And(args.iter().map(clone_expr).collect()),
    FilterExpr::Not(inner) => FilterExpr::Not(Box::new(clone_expr(inner))),
    FilterExpr::Code(StringOrRegex::String(pattern)) => code(pattern),
    FilterExpr::Code(StringOrRegex::Regex(regex)) => {
      FilterExpr::Code(StringOrRegex::Regex(regex.clone()))
    }
    _ => unreachable!("only code leaves are used here"),
  }
}

fn set(names: &[&str]) -> BTreeSet<String> {
  names.iter().map(ToString::to_string).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn absent_literal_skips_every_chunk() {
  let (ran, invoked) = check(vec![code("NEVER_PRESENT_MARK")]).await;
  assert!(ran.is_empty());
  assert!(invoked.is_empty(), "every chunk must be optimized before its hooks: {invoked:?}");
  // A `g` regex and an alternation of absent literals are provable too.
  let (_, invoked) = check(vec![regex("NEVER_(?:PRESENT|THERE)_MARK\\w*", "g")]).await;
  assert!(invoked.is_empty(), "{invoked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn text_outside_module_sources_counts() {
  // Each literal reaches the render only through the compiler: a constant inlined from another
  // chunk, a decoded escape, a deconflicted name, a generated CommonJS wrapper name, a define.
  for (literal, chunk) in [
    ("INLINED_CONST_VALUE", "a"),
    ("__ESCAPED_MARK", "b"),
    ("collideLocal$1", "a"),
    ("require_cjs_dep", "b"),
    ("DEFINE_VALUE_MARK", "a"),
    ("TEMPLATE_", "lazy"),
  ] {
    let (ran, _) = check(vec![code(literal)]).await;
    assert!(ran.contains(chunk), "{literal}: {ran:?}");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn present_literal_routes_only_other_chunks() {
  let (ran, invoked) = check(vec![regex("PLAIN_[A-Z]", "g")]).await;
  assert_eq!(ran, set(&["a"]));
  assert_eq!(invoked, set(&["a"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn unprovable_filters_keep_hooks() {
  // No literal starts every match.
  let (ran, invoked) = check(vec![regex("\\w+_ESCAPED_MARK", "")]).await;
  assert_eq!(ran, set(&["b"]));
  assert!(invoked.len() > 1, "{invoked:?}");
  // A literal that keywords contain.
  let (_, invoked) = check(vec![code("port")]).await;
  assert!(invoked.len() > 1, "{invoked:?}");
  // `not` of an absent literal is true everywhere.
  let (ran, _) = check(vec![FilterExpr::Not(Box::new(code("NEVER_PRESENT_MARK")))]).await;
  assert!(ran.len() > 1, "{ran:?}");
  // Only an exclude: no include, so the filter matches unless excluded.
  let (ran, _) = check_kinds(vec![FilterExprKind::Exclude(code("NEVER_PRESENT_MARK"))]).await;
  assert!(ran.len() > 1, "{ran:?}");
  // An `or` with an unprovable branch.
  let (_, invoked) =
    check(vec![FilterExpr::Or(vec![code("NEVER_PRESENT_MARK"), regex("\\w+_NEVER", "")])]).await;
  assert!(invoked.len() > 1, "{invoked:?}");
  // An `and` with a provably absent branch decides.
  let (_, invoked) =
    check(vec![FilterExpr::And(vec![code("NEVER_PRESENT_MARK"), regex("\\w+_NEVER", "")])]).await;
  assert!(invoked.is_empty(), "{invoked:?}");
}
