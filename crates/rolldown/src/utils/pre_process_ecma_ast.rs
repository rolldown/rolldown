use std::path::Path;

use arcstr::ArcStr;
use oxc::ast::ast::CommentContent;
use oxc::ast::ast::Program;
use oxc::ast::ast::{
  BindingPattern, Declaration, ExportDefaultDeclarationKind, Expression, Function, Statement,
  VariableDeclarator,
};
use oxc::ast_visit::{VisitJs, VisitJsMut, walk_js, walk_js_mut};
use oxc::diagnostics::{LabeledSpan, Severity as OxcSeverity};
use oxc::minifier::{CompressOptions, Compressor, TreeShakeOptions};
use oxc::semantic::{ScopeFlags, Scoping, Stats, SymbolId};
use oxc::syntax::symbol::SymbolFlags;
use oxc::transformer::Transformer;
use oxc::transformer_plugins::{
  InjectGlobalVariables, ReplaceGlobalDefines, ReplaceGlobalDefinesConfig,
};
use oxc_str::CompactStr;

use rolldown_common::{ConstExportMeta, ConstantValue, ModuleId, NormalizedBundlerOptions};
use rolldown_ecmascript::{EcmaAst, WithMutFields, semantic_builder_for_transform};
use rolldown_ecmascript_utils::contains_script_closing_tag;
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult, EventKind, Severity};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_scanner::facade_symbol_reserve;
use crate::types::oxc_parse_type::OxcParseType;

use super::parse_to_ecma_ast::ParseToEcmaAstResult;
use super::tweak_ast_for_scanning::{DeferPhaseRemoval, PreProcessor};

/// The span and the message of the warning for a deferred import that `PreProcessor` lowers.
fn import_defer_removal_warning(
  removal: DeferPhaseRemoval,
  is_dev_mode: bool,
) -> (oxc::span::Span, &'static str) {
  match removal {
    // `prepare_build_context` turns `experimental.importDefer` off in dev mode.
    DeferPhaseRemoval::OptionOff(span) if is_dev_mode => (
      span,
      "`import defer` is currently lowered to a normal import in dev mode. This changes execution timing because side effects run immediately instead of when the deferred import is first used. Dev mode does not support the deferred evaluation yet, also when `experimental.importDefer` is `true`.",
    ),
    DeferPhaseRemoval::OptionOff(span) => (
      span,
      "`import defer` is currently lowered to a normal import. This changes execution timing because side effects run immediately instead of when the deferred import is first used. Set `experimental.importDefer` to `true` to keep the deferred evaluation.",
    ),
    DeferPhaseRemoval::NonStaticSpecifier(span) => (
      span,
      "`import.defer()` with a specifier that is not a static string is lowered to `import()`. The module evaluates when it loads, not at the first access to its namespace.",
    ),
    DeferPhaseRemoval::IgnoredByComment(span) => (
      span,
      "`import.defer()` with a `/* @vite-ignore */` comment is lowered to `import()`. The module evaluates when it loads, not at the first access to its namespace.",
    ),
  }
}

#[derive(Debug)]
pub struct GlobalDefineConfig {
  config: ReplaceGlobalDefinesConfig,
  /// Root identifier segment of every non-`import.meta`, non-`this` define key
  /// (after stripping any `"typeof "` prefix). E.g.:
  /// - `"process.env.NODE_ENV"` -> `"process"`
  /// - `"typeof window.foo"` -> `"window"`
  /// - `"__DEV__"` -> `"__DEV__"`
  root_identifiers: FxHashSet<CompactStr>,
  /// True if any define targets `import.meta` (bare, property chain, wildcard, or `typeof`).
  has_import_meta: bool,
  /// True if any define targets `this` (`this`, `this.foo`, `typeof this`, `typeof this.foo`).
  has_this: bool,
}

impl GlobalDefineConfig {
  pub fn new<S: AsRef<str>>(
    defines: &[(S, S)],
  ) -> Result<Self, Vec<oxc::diagnostics::OxcDiagnostic>> {
    let config = ReplaceGlobalDefinesConfig::new(defines)?;
    let mut root_identifiers = FxHashSet::default();
    let mut has_import_meta = false;
    let mut has_this = false;

    for (raw_key, _) in defines {
      let key = raw_key.as_ref();
      let stripped = key.strip_prefix("typeof ").unwrap_or(key);
      let mut parts = stripped.split('.');
      let first = parts.next().expect("validated define key has at least one segment");
      let second = parts.next();
      if first == "import" && second == Some("meta") {
        has_import_meta = true;
      } else if first == "this" {
        has_this = true;
      } else {
        root_identifiers.insert(CompactStr::new(first));
      }
    }

    Ok(Self { config, root_identifiers, has_import_meta, has_this })
  }

  pub fn config(&self) -> &ReplaceGlobalDefinesConfig {
    &self.config
  }

  pub fn has_root_identifiers(&self) -> bool {
    !self.root_identifiers.is_empty()
  }

  pub fn matches_identifier(&self, name: &str) -> bool {
    self.root_identifiers.contains(name)
  }

  pub fn may_match(
    &self,
    scoping: &Scoping,
    source_bytes: &[u8],
    has_ambient_define_match: bool,
    has_lazy_export: bool,
    has_transform_ast_plugins: bool,
  ) -> bool {
    if has_lazy_export && !has_transform_ast_plugins {
      return false;
    }
    if has_ambient_define_match {
      return true;
    }
    // Safe against Unicode escapes: `oxc_parser` rejects escapes on `Kind::Meta` and `Kind::This`.
    // Searching for `b"meta"` also matches spaced/commented forms (`import . meta`, `import/*c*/.meta`),
    // while `has_transform_ast_plugins` conservatively covers synthetic AST nodes not present in source.
    if self.has_import_meta
      && (has_transform_ast_plugins || memchr::memmem::find(source_bytes, b"meta").is_some())
    {
      return true;
    }
    if self.has_this
      && (has_transform_ast_plugins || memchr::memmem::find(source_bytes, b"this").is_some())
    {
      return true;
    }
    if !self.root_identifiers.is_empty() {
      let unresolved = scoping.root_unresolved_references();
      if self.root_identifiers.len() <= unresolved.len() {
        if self.root_identifiers.iter().any(|ident| unresolved.contains_key(ident.as_str())) {
          return true;
        }
      } else if unresolved.keys().any(|ident| self.root_identifiers.contains(ident.as_str())) {
        return true;
      }
    }
    false
  }
}

/// Extract top-level TypeScript enum member constant values (before Step 3 transforms enums)
/// and detect whether any referenced TypeScript ambient declaration matches a configured global
/// define root identifier.
///
/// Enums and ambient declarations are TypeScript-only constructs, so plain JS/JSX modules skip
/// the full symbol-table walk entirely.
fn extract_ts_enum_values_and_ambient_match(
  scoping: &Scoping,
  parsed_type: &OxcParseType,
  replace_global_define_config: Option<&GlobalDefineConfig>,
) -> (FxHashMap<CompactStr, FxHashMap<CompactStr, ConstExportMeta>>, bool) {
  if !matches!(parsed_type, OxcParseType::Ts | OxcParseType::Tsx) {
    debug_assert!(
      !scoping.symbol_ids().any(|id| scoping.symbol_flags(id).is_ambient()),
      "non-TypeScript module unexpectedly contains an ambient symbol"
    );
    return (FxHashMap::default(), false);
  }

  let mut enum_values: FxHashMap<CompactStr, FxHashMap<CompactStr, ConstExportMeta>> =
    FxHashMap::default();
  let mut has_ambient_define_match = false;

  // Walk enum declarations → body scopes → member bindings to collect values, and detect
  // referenced ambient bindings matching a global define.
  for symbol_id in scoping.symbol_ids() {
    let flags = scoping.symbol_flags(symbol_id);
    if !has_ambient_define_match
      && flags.is_ambient()
      && let Some(define_config) = replace_global_define_config
      && define_config.has_root_identifiers()
      && !scoping.get_resolved_reference_ids(symbol_id).is_empty()
      && define_config.matches_identifier(scoping.symbol_name(symbol_id))
    {
      has_ambient_define_match = true;
    }
    if !(flags.is_const_enum() || flags.contains(SymbolFlags::RegularEnum))
      || scoping.symbol_scope_id(symbol_id) != scoping.root_scope_id()
    {
      continue;
    }
    let Some(body_scopes) = scoping.get_enum_body_scopes(symbol_id) else { continue };
    let members = enum_values.entry(CompactStr::from(scoping.symbol_name(symbol_id))).or_default();

    for &body_scope in body_scopes {
      for (member_name, &member_sym) in scoping.get_bindings(body_scope) {
        if let Some(value) = scoping.get_enum_member_value(member_sym) {
          let rolldown_value = match value {
            oxc::syntax::constant_value::ConstantValue::Number(n) => ConstantValue::Number(*n),
            oxc::syntax::constant_value::ConstantValue::String(s) => {
              ConstantValue::String(s.to_string())
            }
          };
          members.insert(
            CompactStr::from(member_name.as_str()),
            ConstExportMeta::new(rolldown_value, false),
          );
        }
      }
    }
  }

  (enum_values, has_ambient_define_match)
}

#[derive(Default)]
pub struct PreProcessEcmaAst {
  /// Semantic statistics.
  stats: Stats,
}

impl PreProcessEcmaAst {
  #[expect(clippy::too_many_arguments)]
  pub fn build(
    &mut self,
    mut ast: EcmaAst,
    stable_id: &str,
    module_id: &ModuleId,
    should_warn_on_invalid_annotation: bool,
    parsed_type: &OxcParseType,
    replace_global_define_config: Option<&GlobalDefineConfig>,
    bundle_options: &NormalizedBundlerOptions,
    has_lazy_export: bool,
    has_transform_ast_plugins: bool,
  ) -> BuildResult<ParseToEcmaAstResult> {
    let resolved_id = module_id.as_str();
    let source = ast.source().clone();

    let is_dev_mode = bundle_options.is_dev_mode_enabled();
    let is_not_js = !matches!(parsed_type, OxcParseType::Js);
    let should_run_transformer = is_not_js
      || bundle_options.transform_options.should_transform_js
      // Run transformer on JS files containing `</script` to handle tagged template literals.
      || contains_script_closing_tag(source.as_bytes());
    let should_run_dce = bundle_options.treeshake.is_some() && !has_lazy_export;
    let may_reuse_initial_scoping = !should_run_transformer && !should_run_dce;

    // Step 0: Move directive comments attached to 0 so that it's not removed when the directives are removed
    if !ast.program().directives.is_empty() && !ast.program().comments.is_empty() {
      // SAFETY: Only comment offsets are changed.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, .. }| {
        let mut i = 0;
        for directive in &program.directives {
          while i < program.comments.len() {
            let comment = &mut program.comments[i];
            if comment.attached_to == directive.span.start {
              comment.attached_to = 0;
            } else if comment.attached_to > directive.span.start {
              break;
            }
            i += 1;
          }
        }
      });
    }

    // Step 1: Build initial semantic data and check for semantic errors.
    let mut reserved_facade_symbols: u32 = 0;
    let cell = ast.program_cell();
    let semantic_ret = cell.with_dependent(|_owner, dep| {
      let builder = semantic_builder_for_transform().with_check_syntax_error(true);
      if may_reuse_initial_scoping {
        reserved_facade_symbols = facade_symbol_reserve(&dep.program, is_dev_mode);
        // Zero extra AST pass: SemanticBuilder::build calls Stats::count internally when with_stats is omitted.
        let mut stats = Stats::count(&dep.program);
        stats.symbols = stats.symbols.saturating_add(reserved_facade_symbols);
        builder.with_stats(stats).build(&dep.program)
      } else {
        builder.build(&dep.program)
      }
    });

    let diagnostics = semantic_ret.diagnostics;
    if diagnostics.has_errors() {
      return Err(
        BuildDiagnostic::from_oxc_diagnostics(
          diagnostics.into_iter().filter(|d| d.severity == OxcSeverity::Error),
          &source,
          resolved_id,
          Severity::Error,
          EventKind::ParseError,
        )
        .into(),
      );
    }
    let mut warnings = BuildDiagnostic::from_oxc_diagnostics(
      diagnostics,
      &source,
      resolved_id,
      Severity::Warning,
      EventKind::ParseError,
    );
    // Surface invalid annotations flagged by oxc (issue #8898).
    // oxc marks misplaced `PURE` and `NO_SIDE_EFFECTS` comments with their
    // respective `NotApplied` variants when the parser cannot apply them.
    // Aligns with Rollup's `INVALID_ANNOTATION` log code.
    if should_warn_on_invalid_annotation {
      warnings.extend(invalid_annotation_warnings(cell.program(), &source, resolved_id));
    }

    self.stats = semantic_ret.semantic.stats();
    let mut scoping = Some(semantic_ret.semantic.into_scoping());
    self.clear_no_side_effects_replaceable_by_eval(&mut ast, &mut scoping, reserved_facade_symbols);

    // Extract enum member values before the transformer converts enums (and detect referenced
    // TS ambient bindings that may match global defines).
    let (enum_values_by_name, has_ambient_define_match) = extract_ts_enum_values_and_ambient_match(
      scoping.as_ref().unwrap(),
      parsed_type,
      replace_global_define_config,
    );

    // Step 2: Run define plugin.
    if let Some(define_config) = replace_global_define_config
      && define_config.may_match(
        scoping.as_ref().unwrap(),
        source.as_bytes(),
        has_ambient_define_match,
        has_lazy_export,
        has_transform_ast_plugins,
      )
    {
      Self::run_replace_global_defines(
        &mut ast,
        &mut scoping,
        &mut reserved_facade_symbols,
        define_config,
      );
    }

    // Step 3: Transform TypeScript and jsx.
    // Note: Currently, the newest syntax oxc_transform can lower is ES2026
    // explicit resource management (`using`); the ES2025 regexp features are
    // not transformed. `LOWERABLE_ES_FEATURES` in `rolldown_common` holds the
    // full list `should_transform_js` is decided from.
    let mut preserve_jsx = false;
    if should_run_transformer {
      // SAFETY: Transformer allocates new nodes in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|fields| {
        // Pass file path only for non-JS modules (TS/TSX/JSX) to enable tsconfig discovery.
        // For plain JS files, we skip tsconfig lookup since they don't need TS-specific transformations.
        let transform_options = bundle_options
          .transform_options
          .options_for_file(is_not_js.then_some(Path::new(module_id.raw_id())), &mut warnings)?;
        if !transform_options.jsx.jsx_plugin {
          preserve_jsx = true;
        }

        let scoping = self.recreate_scoping(&mut scoping, fields.program);
        reserved_facade_symbols = 0;
        // Import attributes are not part of the file name, e.g. `_jsxFileName`.
        let stable_path =
          stable_id.strip_suffix(module_id.attributes_suffix()).unwrap_or(stable_id);
        let ret = Transformer::new(fields.allocator, Path::new(stable_path), &transform_options)
          .build_with_scoping(scoping, fields.program);

        let diagnostics = ret.diagnostics;
        if diagnostics.has_errors() {
          return Err(BatchedBuildDiagnostic::from(BuildDiagnostic::from_oxc_diagnostics(
            diagnostics.into_iter().filter(|d| d.severity == OxcSeverity::Error),
            &source,
            resolved_id,
            Severity::Error,
            EventKind::TransformError,
          )));
        }
        warnings.extend(BuildDiagnostic::from_oxc_diagnostics(
          diagnostics,
          &source,
          resolved_id,
          Severity::Warning,
          EventKind::ToleratedTransform,
        ));
        Ok(())
      })?;
    }

    let program = ast.program();
    debug_assert!(
      program.source_type.is_javascript(),
      "ECMAScript transform must produce a JavaScript AST"
    );

    // Step 4: Run inject plugin.
    if !bundle_options.inject.is_empty() {
      self.run_inject_global_variables(
        &mut ast,
        &mut scoping,
        &mut reserved_facade_symbols,
        bundle_options,
        should_run_dce,
        is_dev_mode,
      );
    }

    // Step 5: Run DCE.
    // Avoid DCE for lazy export.
    if should_run_dce {
      // SAFETY: Compressor uses the program's arena for replacement nodes.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let scoping = self.recreate_scoping(&mut scoping, program);
        let mut treeshake = TreeShakeOptions::from(&bundle_options.treeshake);
        treeshake.invalid_import_side_effects = true;
        let options = CompressOptions {
          target: bundle_options.transform_options.target.clone(),
          treeshake,
          ..CompressOptions::dce()
        };
        Compressor::new(allocator).dead_code_elimination_with_scoping(program, scoping, options);
      });
    }

    // Step 6: Modify AST for Rolldown.
    // SAFETY: PreProcessor builds new nodes in the program's arena.
    let (scoping, import_defer_spans, facade_symbol_reserve) = unsafe { ast.program_cell_mut() }
      .with_mut(|WithMutFields { program, allocator, .. }| {
        self.run_pre_processor(program, allocator, scoping, reserved_facade_symbols, bundle_options)
      });

    warnings.extend(import_defer_spans.into_iter().map(|removal| {
      let (span, message) = import_defer_removal_warning(removal, is_dev_mode);
      BuildDiagnostic::oxc_error(
        source.clone(),
        resolved_id.to_string(),
        String::new(),
        message.to_string(),
        vec![LabeledSpan::at(span.start..span.end, "The deferred phase is removed here.")],
        EventKind::UnsupportedFeatureError,
      )
      .with_severity_warning()
    }));

    let enum_member_value_map = enum_values_by_name
      .into_iter()
      .filter_map(|(name, members)| {
        Some((scoping.get_root_binding(name.as_str().into())?, members))
      })
      .collect();

    Ok(ParseToEcmaAstResult {
      ast,
      scoping,
      facade_symbol_reserve,
      has_lazy_export,
      warnings,
      preserve_jsx,
      enum_member_value_map,
    })
  }

  fn run_replace_global_defines(
    ast: &mut EcmaAst,
    scoping: &mut Option<Scoping>,
    reserved_facade_symbols: &mut u32,
    define_config: &GlobalDefineConfig,
  ) {
    // SAFETY: ReplaceGlobalDefines builds replacement expressions in the program's arena.
    unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
      let prev_scoping = scoping.take().unwrap();
      let prev_references_len = prev_scoping.references_len();
      let ret = ReplaceGlobalDefines::new(allocator, define_config.config().clone())
        .build(prev_scoping, program);
      if !ret.changed && ret.scoping.references_len() == prev_references_len {
        *scoping = Some(ret.scoping);
      } else {
        // Either `ret.changed == true`, or a non-assignable define on an assignment LHS
        // (`FOO = 1` with `FOO -> bar()`) called `parse_value()` -> `UpdateReplacedExpression`
        // before rejecting the assignment target, leaving phantom references in `ret.scoping`
        // even though `ret.changed == false`. Drop `ret.scoping` cleanly in both cases.
        *reserved_facade_symbols = 0;
      }
    });
  }

  fn run_inject_global_variables(
    &mut self,
    ast: &mut EcmaAst,
    scoping: &mut Option<Scoping>,
    reserved_facade_symbols: &mut u32,
    bundle_options: &NormalizedBundlerOptions,
    should_run_dce: bool,
    is_dev_mode: bool,
  ) {
    // SAFETY: InjectGlobalVariables builds its imports and references in the program's arena.
    unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
      let new_scoping = if let Some(existing) = scoping.take() {
        existing
      } else if !should_run_dce {
        // Step 2 or Step 3 mutated the AST (or polluted `scoping`) and consumed `scoping`, while
        // Step 5 (DCE) will not run. Count fresh post-transform stats and reserve exact
        // post-transform facade capacity so Step 6 can reuse this `Scoping` without arena
        // reallocation if `!ret.changed`.
        let step4_reserve = facade_symbol_reserve(program, is_dev_mode);
        *reserved_facade_symbols = step4_reserve;
        self.build_scoping_counting_stats(program, step4_reserve)
      } else {
        *reserved_facade_symbols = 0;
        self.build_scoping(program, 0)
      };
      let inject_config = bundle_options.oxc_inject_global_variables_config.clone();
      let ret = InjectGlobalVariables::new(allocator, inject_config).build(new_scoping, program);
      if ret.changed {
        *reserved_facade_symbols = 0;
      } else {
        *scoping = Some(ret.scoping);
      }
    });
  }

  fn run_pre_processor<'ast>(
    &mut self,
    program: &mut Program<'ast>,
    allocator: &'ast oxc::allocator::Allocator,
    scoping: Option<Scoping>,
    reserved_facade_symbols: u32,
    bundle_options: &NormalizedBundlerOptions,
  ) -> (Scoping, Vec<DeferPhaseRemoval>, u32) {
    let mut pre_processor = PreProcessor::new(
      allocator,
      bundle_options.keep_names,
      Some(&bundle_options.drop_labels),
      bundle_options.experimental.is_import_defer_enabled(),
    );
    pre_processor.visit_program(program);
    let defer_spans = pre_processor.take_defer_spans();
    let facade_symbol_reserve =
      facade_symbol_reserve(program, bundle_options.is_dev_mode_enabled());
    // See internal-docs/ast-mutation/implementation.md
    let scoping = if !pre_processor.invalidated_scoping()
      && let Some(mut scoping) = scoping
    {
      debug_assert_eq!(facade_symbol_reserve, reserved_facade_symbols);
      if facade_symbol_reserve > reserved_facade_symbols {
        scoping.reserve((facade_symbol_reserve - reserved_facade_symbols) as usize, 0, 0);
      }
      scoping
    } else {
      self.build_scoping(program, facade_symbol_reserve)
    };
    (scoping, defer_spans, facade_symbol_reserve)
  }

  /// oxc treats every call of a `@__NO_SIDE_EFFECTS__` binding as pure. Direct `eval` can replace
  /// a `let`, a `var` or a function declaration without a write reference, so drop the
  /// annotation of each such binding before the dead code elimination runs.
  fn clear_no_side_effects_replaceable_by_eval(
    &mut self,
    ast: &mut EcmaAst,
    scoping: &mut Option<Scoping>,
    extra_symbols: u32,
  ) {
    let scoping_ref = scoping.as_ref().unwrap();
    if !scoping_ref.root_scope_flags().contains_direct_eval() {
      return;
    }
    let symbols = scoping_ref
      .no_side_effects()
      .iter()
      .copied()
      .filter(|&symbol_id| {
        !scoping_ref.symbol_flags(symbol_id).is_const_variable()
          && scoping_ref.scope_flags(scoping_ref.symbol_scope_id(symbol_id)).contains_direct_eval()
      })
      .collect::<FxHashSet<_>>();
    if symbols.is_empty() {
      return;
    }
    // SAFETY: The visitor only clears annotations and rebuilds semantic IDs.
    unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, .. }| {
      ClearNoSideEffects { symbols: &symbols }.visit_program(program);
      *scoping = Some(self.build_scoping(program, extra_symbols));
    });
  }

  fn recreate_scoping(&mut self, scoping: &mut Option<Scoping>, program: &Program<'_>) -> Scoping {
    if let Some(scoping) = scoping.take() {
      return scoping;
    }
    self.build_scoping(program, 0)
  }

  /// Builds a scoping with room for `extra_symbols` more symbols than the previous build created.
  fn build_scoping(&mut self, program: &Program<'_>, extra_symbols: u32) -> Scoping {
    let ret = semantic_builder_for_transform()
      // Preallocate memory for the underlying data structures.
      .with_stats(Stats { symbols: self.stats.symbols.saturating_add(extra_symbols), ..self.stats })
      .build(program)
      .semantic;
    self.stats = ret.stats();
    ret.into_scoping()
  }

  /// Counts fresh `Stats` on `program` and builds a scoping with room for `extra_symbols`
  /// additional symbols.
  fn build_scoping_counting_stats(&mut self, program: &Program<'_>, extra_symbols: u32) -> Scoping {
    let mut stats = Stats::count(program);
    stats.symbols = stats.symbols.saturating_add(extra_symbols);
    let ret = semantic_builder_for_transform().with_stats(stats).build(program).semantic;
    self.stats = ret.stats();
    ret.into_scoping()
  }
}

fn function_declaration_stmt_start(stmt: &Statement<'_>) -> Option<u32> {
  match stmt {
    Statement::FunctionDeclaration(decl) => Some(decl.span.start),
    Statement::ExportDeclaration(e) => match &e.declaration {
      Declaration::FunctionDeclaration(decl) => Some(decl.span.start),
      _ => None,
    },
    Statement::ExportDefaultDeclaration(e) => match &e.declaration {
      ExportDefaultDeclarationKind::FunctionDeclaration(decl) => Some(decl.span.start),
      _ => None,
    },
    _ => None,
  }
}

struct FunctionDeclarationStartMatcher {
  target_statement_starts: FxHashSet<u32>,
  matched_statement_starts: FxHashSet<u32>,
  remaining_target_count: usize,
}

impl FunctionDeclarationStartMatcher {
  fn new(target_statement_starts: FxHashSet<u32>) -> Self {
    let remaining_target_count = target_statement_starts.len();
    Self {
      target_statement_starts,
      matched_statement_starts: FxHashSet::default(),
      remaining_target_count,
    }
  }
}

impl<'ast> VisitJs<'ast> for FunctionDeclarationStartMatcher {
  fn visit_program(&mut self, program: &Program<'ast>) {
    for stmt in &program.body {
      if self.remaining_target_count == 0 {
        break;
      }
      self.visit_statement(stmt);
    }
  }

  fn visit_statement(&mut self, stmt: &Statement<'ast>) {
    if self.remaining_target_count == 0 {
      return;
    }
    if let Some(start) = function_declaration_stmt_start(stmt) {
      if self.target_statement_starts.contains(&start)
        && self.matched_statement_starts.insert(start)
      {
        self.remaining_target_count -= 1;
      }
    }
    if self.remaining_target_count > 0 {
      walk_js::walk_statement(self, stmt);
    }
  }
}

/// Drops `@__NO_SIDE_EFFECTS__` from the functions that initialize `symbols`.
struct ClearNoSideEffects<'a> {
  symbols: &'a FxHashSet<SymbolId>,
}

impl<'ast> VisitJsMut<'ast> for ClearNoSideEffects<'_> {
  fn visit_function(&mut self, func: &mut Function<'ast>, flags: ScopeFlags) {
    if func.id.as_ref().is_some_and(|id| self.symbols.contains(&id.symbol_id())) {
      func.pure = false;
    }
    walk_js_mut::walk_function(self, func, flags);
  }

  fn visit_variable_declarator(&mut self, decl: &mut VariableDeclarator<'ast>) {
    if let BindingPattern::BindingIdentifier(id) = &decl.id
      && self.symbols.contains(&id.symbol_id())
    {
      match &mut decl.init {
        Some(Expression::FunctionExpression(func)) => func.pure = false,
        Some(Expression::ArrowFunctionExpression(func)) => func.pure = false,
        _ => {}
      }
    }
    walk_js_mut::walk_variable_declarator(self, decl);
  }
}

fn invalid_annotation_warnings(
  program: &Program<'_>,
  source: &ArcStr,
  resolved_id: &str,
) -> Vec<BuildDiagnostic> {
  let not_applied_comments: Vec<_> = program
    .comments
    .iter()
    .filter(|comment| {
      matches!(
        comment.content,
        CommentContent::PureNotApplied | CommentContent::NoSideEffectsNotApplied
      )
    })
    .collect();

  if not_applied_comments.is_empty() {
    return Vec::new();
  }

  let target_statement_starts: FxHashSet<u32> = not_applied_comments
    .iter()
    .filter(|comment| comment.content == CommentContent::PureNotApplied)
    .map(|comment| comment.attached_to)
    .collect();
  let mut function_declaration_start_matcher =
    FunctionDeclarationStartMatcher::new(target_statement_starts);
  function_declaration_start_matcher.visit_program(program);

  not_applied_comments
    .into_iter()
    .map(|comment| {
      let span = comment.span;
      let annotation = source[span.start as usize..span.end as usize].to_string();
      let is_before_function_declaration = comment.content == CommentContent::PureNotApplied
        && function_declaration_start_matcher
          .matched_statement_starts
          .contains(&comment.attached_to);
      BuildDiagnostic::invalid_annotation(
        resolved_id.to_string(),
        annotation,
        source.clone(),
        span,
        is_before_function_declaration,
        comment.content == CommentContent::NoSideEffectsNotApplied,
      )
      .with_severity_warning()
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use oxc::ast::AstKind;
  use oxc::ast_visit::Visit;
  use oxc::semantic::NodeId;
  use oxc::span::SourceType;
  use rolldown_common::{BundlerOptions, InjectImport, ModuleId, TreeshakeOptions, TsConfig};
  use rolldown_ecmascript::{EcmaAst, EcmaCompiler, semantic_builder_for_transform};
  use rolldown_error::Severity;

  use crate::ast_scanner::facade_symbol_reserve;
  use crate::types::oxc_parse_type::OxcParseType;
  use crate::utils::prepare_build_context::prepare_build_context;

  use super::{
    GlobalDefineConfig, PreProcessEcmaAst, extract_ts_enum_values_and_ambient_match,
    invalid_annotation_warnings,
  };

  struct NodeIdCollector {
    ids: Vec<NodeId>,
  }

  impl<'ast> Visit<'ast> for NodeIdCollector {
    fn enter_node(&mut self, kind: AstKind<'ast>) {
      self.ids.push(kind.node_id());
    }
  }

  fn collect_node_ids(ast: &mut EcmaAst) -> Vec<NodeId> {
    let mut collector = NodeIdCollector { ids: Vec::new() };
    collector.visit_program(ast.program());
    collector.ids
  }

  #[test]
  fn invalid_annotations_have_warning_severity_and_matching_guidance() {
    let mut ast = EcmaCompiler::parse(
      "main.js",
      "/* #__PURE__ */ globalThis.foo; /* #__NO_SIDE_EFFECTS__ */ globalThis.bar;",
      SourceType::default(),
    )
    .unwrap();
    let source = ast.source().clone();
    let warnings = invalid_annotation_warnings(ast.program(), &source, "main.js");

    assert_eq!(warnings.len(), 2);
    for (warning, anchor) in warnings.iter().zip(["pure", "no-side-effects"]) {
      assert_eq!(warning.severity(), Severity::Warning);
      let rendered = warning.to_diagnostic().convert_to_string(false);
      assert!(rendered.contains(&format!(
        "Correct annotation placement: https://rolldown.rs/in-depth/dead-code-elimination#{anchor}"
      )));
    }
  }

  struct MayMatchCase {
    name: &'static str,
    defines: &'static [(&'static str, &'static str)],
    source: &'static str,
    parsed_type: OxcParseType,
    has_lazy_export: bool,
    has_transform_ast_plugins: bool,
    expected: bool,
  }

  impl MayMatchCase {
    const fn js(
      name: &'static str,
      defines: &'static [(&'static str, &'static str)],
      source: &'static str,
      expected: bool,
    ) -> Self {
      Self {
        name,
        defines,
        source,
        parsed_type: OxcParseType::Js,
        has_lazy_export: false,
        has_transform_ast_plugins: false,
        expected,
      }
    }
  }

  fn assert_define_may_match(case: &MayMatchCase) {
    let config = GlobalDefineConfig::new(case.defines).unwrap();
    let source_type = match case.parsed_type {
      OxcParseType::Js => SourceType::mjs(),
      OxcParseType::Jsx => SourceType::jsx(),
      OxcParseType::Ts => SourceType::ts(),
      OxcParseType::Tsx => SourceType::tsx(),
    };
    let mut ast = EcmaCompiler::parse("test.js", case.source, source_type).unwrap();
    let scoping = semantic_builder_for_transform().build(ast.program()).semantic.into_scoping();
    let (_, has_ambient) =
      extract_ts_enum_values_and_ambient_match(&scoping, &case.parsed_type, Some(&config));
    let actual = config.may_match(
      &scoping,
      case.source.as_bytes(),
      has_ambient,
      case.has_lazy_export,
      case.has_transform_ast_plugins,
    );
    assert_eq!(actual, case.expected, "may_match mismatch for case: {}", case.name);
  }

  #[test]
  fn global_define_config_may_match_matrix() {
    const BROWSER_DEF: &[(&str, &str)] = &[("process.env.NODE_ENV", "'production'")];
    const LARGE_DEFS: &[(&str, &str)] =
      &[("__A__", "1"), ("__B__", "2"), ("__C__", "3"), ("__D__", "4"), ("__E__", "5")];
    const META_THIS: &[(&str, &str)] = &[("import.meta.env", "{}"), ("this.foo", "1")];

    let cases = [
      MayMatchCase::js(
        "browser skips without process",
        BROWSER_DEF,
        "export const x = foo + bar;",
        false,
      ),
      MayMatchCase::js(
        "browser matches global process",
        BROWSER_DEF,
        "export const x = process.env.NODE_ENV;",
        true,
      ),
      MayMatchCase::js(
        "browser skips shadowed process",
        BROWSER_DEF,
        "const process = { env: { NODE_ENV: 'x' } }; export const x = process.env.NODE_ENV;",
        false,
      ),
      MayMatchCase::js(
        "browser matches unicode process",
        BROWSER_DEF,
        "export const x = \\u0070rocess.env.NODE_ENV;",
        true,
      ),
      MayMatchCase {
        parsed_type: OxcParseType::Ts,
        ..MayMatchCase::js(
          "ts root ambient used",
          &[("__DEV__", "true")],
          "declare const __DEV__: boolean; console.log(__DEV__);",
          true,
        )
      },
      MayMatchCase {
        parsed_type: OxcParseType::Ts,
        ..MayMatchCase::js(
          "ts root ambient unused",
          &[("__DEV__", "true")],
          "declare const __DEV__: boolean; export const x = 1;",
          false,
        )
      },
      MayMatchCase {
        parsed_type: OxcParseType::Ts,
        ..MayMatchCase::js(
          "ts nested ambient used",
          &[("__DEV__", "true")],
          "namespace Ns { declare const __DEV__: boolean; export const x = __DEV__; }",
          true,
        )
      },
      MayMatchCase::js(
        "import.meta bare matches",
        &[("import.meta", "{}")],
        "export const m = import.meta.env.MODE;",
        true,
      ),
      MayMatchCase::js(
        "import.meta wildcard spaced",
        &[("import.meta.*", "undefined")],
        "export const m = import . meta.env.MODE;",
        true,
      ),
      MayMatchCase::js(
        "import.meta chain commented",
        &[("import.meta.env.MODE", "'prod'")],
        "export const m = import/*c*/.meta.env.MODE;",
        true,
      ),
      MayMatchCase::js(
        "typeof import.meta skips without meta",
        &[("typeof import.meta", "'object'")],
        "export const x = 1 + 2;",
        false,
      ),
      MayMatchCase {
        has_transform_ast_plugins: true,
        ..MayMatchCase::js(
          "typeof import.meta.env with transform_ast",
          &[("typeof import.meta.env", "'object'")],
          "export const x = 1 + 2;",
          true,
        )
      },
      MayMatchCase::js(
        "bare this matches",
        &[("this", "undefined")],
        "export const x = this;",
        true,
      ),
      MayMatchCase::js(
        "this.foo skips without this",
        &[("this.foo", "1")],
        "export const x = 42;",
        false,
      ),
      MayMatchCase {
        has_transform_ast_plugins: true,
        ..MayMatchCase::js(
          "typeof this with transform_ast",
          &[("typeof this", "'undefined'")],
          "export const x = 42;",
          true,
        )
      },
      MayMatchCase::js(
        "typeof this.foo matches",
        &[("typeof this.foo", "'string'")],
        "export const x = typeof this.foo;",
        true,
      ),
      MayMatchCase::js(
        "typeof window matches",
        &[("typeof window", "'object'")],
        "export const w = typeof window;",
        true,
      ),
      MayMatchCase::js(
        "typeof globalThis.foo skips absent",
        &[("typeof globalThis.foo", "'number'")],
        "export const x = 1;",
        false,
      ),
      MayMatchCase::js(
        "assignment target matches define root",
        &[("__DEV__", "false")],
        "__DEV__ = 1;",
        true,
      ),
      MayMatchCase::js("large define map matches", LARGE_DEFS, "export const x = __D__;", true),
      MayMatchCase::js(
        "large define map skips unrelated",
        LARGE_DEFS,
        "export const x = otherGlobal;",
        false,
      ),
      MayMatchCase {
        has_lazy_export: true,
        ..MayMatchCase::js(
          "lazy export skips meta/this without transform_ast",
          META_THIS,
          "export default { meta: 'this' };",
          false,
        )
      },
      MayMatchCase {
        has_lazy_export: true,
        has_transform_ast_plugins: true,
        ..MayMatchCase::js(
          "lazy export matches meta/this with transform_ast",
          META_THIS,
          "export default { meta: 'this' };",
          true,
        )
      },
    ];

    for case in &cases {
      assert_define_may_match(case);
    }
  }

  struct InvariantCase {
    name: &'static str,
    source: &'static str,
    parsed_type: OxcParseType,
    treeshake: bool,
    has_lazy_export: bool,
    keep_names: bool,
    drop_labels: &'static [&'static str],
    defines: &'static [(&'static str, &'static str)],
    inject_unused: Option<&'static str>,
    absent_unresolved: Option<&'static str>,
  }

  impl InvariantCase {
    const fn js(name: &'static str, source: &'static str) -> Self {
      Self {
        name,
        source,
        parsed_type: OxcParseType::Js,
        treeshake: false,
        has_lazy_export: false,
        keep_names: false,
        drop_labels: &[],
        defines: &[],
        inject_unused: None,
        absent_unresolved: None,
      }
    }
  }

  fn assert_pre_process_invariants(case: &InvariantCase) {
    let mut raw_options = BundlerOptions {
      treeshake: TreeshakeOptions::Boolean(case.treeshake),
      keep_names: Some(case.keep_names),
      tsconfig: Some(TsConfig::Auto(false)),
      drop_labels: (!case.drop_labels.is_empty())
        .then(|| case.drop_labels.iter().map(|s| (*s).to_string()).collect()),
      inject: case.inject_unused.map(|alias| {
        vec![InjectImport::named(
          "x".to_string(),
          Some(alias.to_string()),
          "unused_pkg".to_string(),
        )]
      }),
      ..Default::default()
    };
    if !case.defines.is_empty() {
      raw_options.define =
        Some(case.defines.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect());
    }

    let build_ctx = prepare_build_context(raw_options).unwrap();
    let define_config =
      (!case.defines.is_empty()).then(|| GlobalDefineConfig::new(case.defines).unwrap());

    let (filename, source_type) = match case.parsed_type {
      OxcParseType::Js => ("test.js", SourceType::mjs()),
      OxcParseType::Jsx => ("test.jsx", SourceType::jsx()),
      OxcParseType::Ts => ("test.ts", SourceType::ts()),
      OxcParseType::Tsx => ("test.tsx", SourceType::tsx()),
    };
    let ast = EcmaCompiler::parse(filename, case.source, source_type).unwrap();
    let module_id = ModuleId::new(filename);

    let mut res = PreProcessEcmaAst::default()
      .build(
        ast,
        filename,
        &module_id,
        false,
        &case.parsed_type,
        define_config.as_ref(),
        &build_ctx.options,
        case.has_lazy_export,
        false,
      )
      .unwrap_or_else(|e| panic!("build failed for case {}: {e:?}", case.name));

    if let Some(absent) = case.absent_unresolved {
      assert!(
        !res.scoping.root_unresolved_references().contains_key(absent),
        "polluted unresolved ref {absent:?} leaked into scoping for case: {}",
        case.name
      );
    }

    assert_eq!(
      res.facade_symbol_reserve,
      facade_symbol_reserve(res.ast.program(), build_ctx.options.is_dev_mode_enabled()),
      "facade_symbol_reserve mismatch for case: {}",
      case.name
    );

    let actual_node_ids = collect_node_ids(&mut res.ast);
    let fresh_scoping = EcmaAst::make_semantic(res.ast.program()).into_scoping();
    let expected_node_ids = collect_node_ids(&mut res.ast);

    assert_eq!(actual_node_ids, expected_node_ids, "NodeId mismatch for case: {}", case.name);
    assert_eq!(
      res.scoping.symbols_len(),
      fresh_scoping.symbols_len(),
      "symbols_len: {}",
      case.name
    );
    assert_eq!(res.scoping.scopes_len(), fresh_scoping.scopes_len(), "scopes_len: {}", case.name);
    assert_eq!(
      res.scoping.references_len(),
      fresh_scoping.references_len(),
      "references_len: {}",
      case.name
    );
    let mut actual_unresolved: Vec<&str> =
      res.scoping.root_unresolved_references().keys().map(oxc_str::Ident::as_str).collect();
    let mut expected_unresolved: Vec<&str> =
      fresh_scoping.root_unresolved_references().keys().map(oxc_str::Ident::as_str).collect();
    actual_unresolved.sort_unstable();
    expected_unresolved.sort_unstable();
    assert_eq!(
      actual_unresolved, expected_unresolved,
      "root_unresolved_references mismatch for case: {}",
      case.name
    );
  }

  #[test]
  fn pre_process_ecma_ast_scoping_and_node_id_invariants() {
    let cases = [
      InvariantCase {
        defines: &[("process.env.NODE_ENV", "'production'")],
        ..InvariantCase::js(
          "unchanged plain js treeshake false",
          "import { a } from './a'; export const x = a + 1;",
        )
      },
      InvariantCase {
        treeshake: true,
        has_lazy_export: true,
        defines: &[("process.env.NODE_ENV", "'production'")],
        ..InvariantCase::js(
          "unchanged lazy export treeshake true",
          "export default { a: 1, meta: 'this' };",
        )
      },
      InvariantCase {
        defines: &[("FOO", "phantomGlobal()")],
        absent_unresolved: Some("phantomGlobal"),
        ..InvariantCase::js(
          "non-assignable define on LHS does not pollute scoping",
          "FOO = 1; export const x = 2;",
        )
      },
      InvariantCase {
        parsed_type: OxcParseType::Ts,
        inject_unused: Some("__UNUSED_INJECT__"),
        ..InvariantCase::js(
          "ts erased import type + unused inject",
          "import type { Foo } from './types'; import { bar } from './bar'; export const x: Foo = bar;",
        )
      },
      InvariantCase {
        parsed_type: OxcParseType::Tsx,
        inject_unused: Some("__UNUSED_INJECT__"),
        ..InvariantCase::js(
          "tsx erased type + jsx runtime import + unused inject",
          "import type { Props } from './p'; export const App = (p: Props) => <div>{p.name}</div>;",
        )
      },
      InvariantCase {
        parsed_type: OxcParseType::Jsx,
        inject_unused: Some("__UNUSED_INJECT__"),
        ..InvariantCase::js(
          "jsx runtime import + unused inject",
          "export const App = () => <span />;",
        )
      },
      InvariantCase {
        defines: &[("FOO", "((a, b, c) => a + b + c)")],
        inject_unused: Some("__UNUSED_INJECT__"),
        ..InvariantCase::js(
          "define adding bindings + unused inject",
          "export const res = FOO(1, 2, 3);",
        )
      },
      InvariantCase::js(
        "out-of-order import hoisting",
        "export const x = 1; import { a } from './a'; console.log(a, x);",
      ),
      InvariantCase::js(
        "top-level multi-declarator var and export const",
        "var a = 1, b = 2; export const c = a, d = b;",
      ),
      InvariantCase {
        keep_names: true,
        ..InvariantCase::js(
          "nested braceless if and block splitting under keep_names",
          "export function run(c) { if (c) var a = () => 1, b = () => 2; { var x = () => 3, y = () => 4; return [a, b, x, y]; } }",
        )
      },
      InvariantCase {
        drop_labels: &["DEBUG"],
        ..InvariantCase::js(
          "drop_labels match",
          "DEBUG: console.log('debug'); export const ok = 1;",
        )
      },
      InvariantCase::js(
        "require conditional transpose",
        "export const m = require(cond ? './a' : './b');",
      ),
      InvariantCase::js(
        "unicode-escaped require conditional transpose",
        "export const m = \\u0072equire(cond ? './a' : './b');",
      ),
      InvariantCase::js(
        "import conditional transpose",
        "export const p = import(cond ? './a' : './b');",
      ),
      InvariantCase::js(
        "import defer and import.defer lowering",
        "import defer * as ns from './a'; export const p = import.defer('./b'); console.log(ns);",
      ),
      InvariantCase {
        defines: &[("LOAD", "require(cond ? './a' : './b')")],
        ..InvariantCase::js("define injecting conditional require", "export const m = LOAD;")
      },
      InvariantCase {
        defines: &[("LOAD", "import(cond ? './a' : './b')")],
        ..InvariantCase::js("define injecting conditional dynamic import", "export const p = LOAD;")
      },
      InvariantCase::js(
        "clear_no_side_effects_replaceable_by_eval",
        "/* @__NO_SIDE_EFFECTS__ */ let f = () => 1; export const y = eval('f()') + f();",
      ),
    ];

    for case in &cases {
      assert_pre_process_invariants(case);
    }
  }
}
