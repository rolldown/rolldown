use std::{path::Path, sync::Arc};

use arcstr::ArcStr;
use oxc::allocator::Allocator;
use oxc::ast::ast::{
  BindingPattern, CommentContent, CommentPlacement, ExportSpecifier, Expression, Function,
  ImportOrExportKind, ModuleExportName, Program, Statement, VariableDeclarator,
};
use oxc::ast::builder::AstBuilder;
use oxc::ast_visit::{VisitJs, VisitJsMut, walk_js, walk_js_mut};
use oxc::diagnostics::{LabeledSpan, Severity as OxcSeverity};
use oxc::minifier::{CompressOptions, Compressor, TreeShakeOptions};
use oxc::semantic::{NodeId, Reference, ReferenceFlags, ScopeFlags, Scoping, Stats, SymbolId};
use oxc::span::SPAN;
use oxc::syntax::symbol::SymbolFlags;
use oxc::transformer::{TransformOptions as OxcTransformOptions, Transformer};
use oxc::transformer_plugins::{
  InjectGlobalVariables, ReplaceGlobalDefines, ReplaceGlobalDefinesConfig,
};
use oxc_str::CompactStr;

use rolldown_common::{
  ConstExportMeta, ConstantValue, ModuleDefFormat, ModuleId, NormalizedBundlerOptions,
  OutputFormat, TransformOptions,
};
use rolldown_ecmascript::{EcmaAst, WithMutFields, semantic_builder_for_transform};
use rolldown_ecmascript_utils::contains_script_closing_tag;
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult, EventKind, Severity};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_scanner::{facade_symbol_reserve, local_tdz_readers};
use crate::types::oxc_parse_type::OxcParseType;

use super::parse_to_ecma_ast::ParseToEcmaAstResult;
use super::tweak_ast_for_scanning::{
  DeferPhaseRemoval, PreProcessor, lower_cjs_wrapper_param_var_declarations,
};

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

/// Extract the member values of top-level enums, and whether the module uses an ambient
/// declaration (`declare const __DEV__`) that a global define can match.
///
/// This runs before Step 3 (transformer) because `optimize_const_enums` / `optimize_enums`
/// remove or rewrite enum declarations, making member values unrecoverable afterward.
///
/// Both const and regular enums are extracted so member accesses can be inlined.
/// Tree-shaking in `include_statements.rs` skips including the enum declaration
/// when a member access will be inlined. Regular enum IIFEs are `@__PURE__`, so
/// they are naturally tree-shaken if no other references keep them alive.
/// Enums and ambient declarations are TypeScript-only constructs, so only Ts/Tsx modules can
/// declare them. For plain JS/JSX modules, skip the full symbol-table walk and the map
/// allocation entirely (the result would always be empty).
///
/// Only top-level enums are collected. The transformer inlines member accesses inside this
/// module, and other modules can only import top-level enums. They are keyed by name here
/// because the symbol ids change when the scoping is rebuilt. A top-level name has one
/// binding, so the final map is keyed by that binding.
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

fn transform_options_for_module(
  options: &TransformOptions,
  module_id: &ModuleId,
  parsed_type: &OxcParseType,
  source: &str,
  scoping: &Scoping,
  warnings: &mut Vec<BuildDiagnostic>,
) -> BuildResult<Option<Arc<OxcTransformOptions>>> {
  if !matches!(parsed_type, OxcParseType::Js) {
    return options.options_for_file(Some(Path::new(module_id.raw_id())), warnings).map(Some);
  }
  let needs_transform =
    options.should_transform_js || contains_script_closing_tag(source.as_bytes());
  let has_decorators = scoping.has_decorators_or_auto_accessors();
  if !needs_transform && !has_decorators {
    return Ok(None);
  }
  let file_path = if has_decorators { module_id.as_path() } else { None };
  let options = options.options_for_file(file_path, warnings)?;
  Ok(
    (needs_transform || options.decorator.transforms_decorators(&options.env, scoping))
      .then_some(options),
  )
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
    module_def_format: ModuleDefFormat,
    should_warn_on_invalid_annotation: bool,
    parsed_type: &OxcParseType,
    replace_global_define_config: Option<&GlobalDefineConfig>,
    bundle_options: &NormalizedBundlerOptions,
    has_lazy_export: bool,
    has_transform_ast_plugins: bool,
  ) -> BuildResult<ParseToEcmaAstResult> {
    let resolved_id = module_id.as_str();
    let source = ast.source().clone();

    // Step 1: Build initial semantic data and check for semantic errors.
    let cell = ast.program_cell();
    let semantic_ret = cell.with_dependent(|_owner, dep| {
      semantic_builder_for_transform().with_check_syntax_error(true).build(&dep.program)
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
    self.clear_no_side_effects_replaceable_by_eval(&mut ast, &mut scoping);

    let (enum_values_by_name, has_ambient_define_match) = extract_ts_enum_values_and_ambient_match(
      scoping.as_ref().unwrap(),
      parsed_type,
      replace_global_define_config,
    );

    // Step 2: Run define plugin.
    if let Some(define_config) = replace_global_define_config {
      let may_match = define_config.may_match(
        scoping.as_ref().unwrap(),
        source.as_bytes(),
        has_ambient_define_match,
        has_lazy_export,
        has_transform_ast_plugins,
      );
      // Debug builds always run the pass, to check that `may_match` follows the rules of oxc.
      if may_match || cfg!(debug_assertions) {
        // SAFETY: ReplaceGlobalDefines builds replacement expressions in the program's arena.
        unsafe { ast.program_cell_mut() }.with_mut(
          |WithMutFields { program, allocator, .. }| {
            let ret = ReplaceGlobalDefines::new(allocator, define_config.config().clone())
              .build(scoping.take().unwrap(), program);
            debug_assert!(
              may_match || !ret.changed,
              "`may_match` missed a define in {resolved_id}"
            );
            if !ret.changed {
              scoping = Some(ret.scoping);
            }
          },
        );
      }
    }

    // Step 3: Run the transformer. Check the updated AST because `define` can introduce decorators.
    let transform_options = transform_options_for_module(
      &bundle_options.transform_options,
      module_id,
      parsed_type,
      &source,
      scoping.get_or_insert_with(|| self.build_scoping(ast.program(), 0)),
      &mut warnings,
    )?;
    let preserve_jsx = transform_options.as_ref().is_some_and(|options| !options.jsx.jsx_plugin);
    if let Some(transform_options) = transform_options {
      // SAFETY: Transformer allocates new nodes in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|fields| {
        let scoping = self.recreate_scoping(&mut scoping, fields.program);
        // The source phase marker and import attributes are not part of the file name, e.g.
        // `_jsxFileName`.
        let stable_path = stable_id.strip_suffix(module_id.raw_id_suffix()).unwrap_or(stable_id);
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
      // SAFETY: InjectGlobalVariables builds its imports and references in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let new_scoping = self.recreate_scoping(&mut scoping, program);
        let inject_config = bundle_options.oxc_inject_global_variables_config.clone();
        let ret = InjectGlobalVariables::new(allocator, inject_config).build(new_scoping, program);
        if !ret.changed {
          scoping = Some(ret.scoping);
        }
      });
    }

    // Step 4.5: Lower root `var exports` / `var module` / `var require` redeclarations before
    // module DCE so Oxc does not fold uninitialized `.js` CJS wrapper parameters to `undefined`.
    if !has_lazy_export
      && !matches!(
        module_def_format,
        ModuleDefFormat::EsmMjs | ModuleDefFormat::EsmMts | ModuleDefFormat::EsmPackageJson
      )
    {
      let has_runtime_require = matches!(bundle_options.format, OutputFormat::Cjs)
        || (bundle_options.format.should_call_runtime_require()
          && bundle_options.polyfill_require_for_esm_format_with_node_platform());
      // SAFETY: `lower_cjs_wrapper_param_var_declarations` builds nodes in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let cur_scoping = self.recreate_scoping(&mut scoping, program);
        if !lower_cjs_wrapper_param_var_declarations(
          allocator,
          program,
          &cur_scoping,
          module_def_format,
          has_runtime_require,
        ) {
          scoping = Some(cur_scoping);
        }
      });
    }

    // Step 5: Run DCE.
    // Avoid DCE for lazy export.
    if bundle_options.treeshake.is_some() && !has_lazy_export {
      // SAFETY: Compressor uses the program's arena for replacement nodes.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let scoping = self.recreate_scoping(&mut scoping, program);
        run_module_dce(allocator, program, scoping, bundle_options);
      });
    }

    // Step 6: Modify AST for Rolldown.
    // SAFETY: PreProcessor builds new nodes in the program's arena.
    let (scoping, import_defer_spans, facade_symbol_reserve) = unsafe { ast.program_cell_mut() }
      .with_mut(|WithMutFields { program, allocator, .. }| {
        let mut pre_processor = PreProcessor::new(
          allocator,
          program,
          Some(&bundle_options.drop_labels),
          bundle_options.experimental.is_import_defer_enabled(),
        );
        pre_processor.visit_program(program);
        let defer_spans = pre_processor.take_defer_spans();
        let facade_symbol_reserve =
          facade_symbol_reserve(program, bundle_options.is_dev_mode_enabled());
        // See internal-docs/ast-mutation/implementation.md
        let scoping = match scoping {
          Some(mut scoping) if !pre_processor.invalidated_scoping() => {
            #[cfg(debug_assertions)]
            assert_scoping_is_current(&scoping, program);
            scoping.reserve(facade_symbol_reserve as usize, 0, 0);
            scoping
          }
          _ => self.build_scoping(program, facade_symbol_reserve),
        };
        (scoping, defer_spans, facade_symbol_reserve)
      });

    let is_dev_mode = bundle_options.is_dev_mode_enabled();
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

  /// oxc treats every call of a `@__NO_SIDE_EFFECTS__` binding as pure. Direct `eval` can replace
  /// a `let`, a `var` or a function declaration without a write reference, so drop the
  /// annotation of each such binding before the dead code elimination runs.
  fn clear_no_side_effects_replaceable_by_eval(
    &mut self,
    ast: &mut EcmaAst,
    scoping: &mut Option<Scoping>,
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
      *scoping = Some(self.recreate_scoping(&mut None, program));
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
      .with_stats(Stats { symbols: self.stats.symbols + extra_symbols, ..self.stats })
      .build(program)
      .semantic;
    self.stats = ret.stats();
    ret.into_scoping()
  }
}

/// Checks that a new semantic build gives the same result as `scoping`. It uses a copy of the
/// program, because the build writes to the AST.
#[cfg(debug_assertions)]
fn assert_scoping_is_current(scoping: &Scoping, program: &Program<'_>) {
  use oxc::allocator::CloneIn;

  fn summary(scoping: &Scoping) -> impl PartialEq + std::fmt::Debug {
    let symbols = scoping
      .symbol_ids()
      .map(|id| {
        (
          scoping.symbol_name(id).to_string(),
          scoping.symbol_flags(id),
          scoping.symbol_scope_id(id),
          scoping.symbol_declaration(id),
          scoping.get_resolved_reference_ids(id).to_vec(),
        )
      })
      .collect::<Vec<_>>();
    let unresolved = scoping
      .root_unresolved_references()
      .iter()
      .map(|(name, ids)| (name.to_string(), ids.to_vec()))
      .collect::<std::collections::BTreeMap<_, _>>();
    (symbols, unresolved, scoping.references_len(), scoping.scopes_len())
  }

  let allocator = Allocator::default();
  let program = program.clone_in_with_semantic_ids(&allocator);
  let fresh = semantic_builder_for_transform().build(&program).semantic.into_scoping();
  assert_eq!(
    summary(scoping),
    summary(&fresh),
    "`PreProcessor` must set `invalidated_scoping` when it changes the AST"
  );
}

fn run_module_dce<'ast>(
  allocator: &'ast Allocator,
  program: &mut Program<'ast>,
  mut scoping: Scoping,
  options: &NormalizedBundlerOptions,
) {
  let mut treeshake = TreeShakeOptions::from(&options.treeshake);
  treeshake.invalid_import_side_effects = true;
  let compress = CompressOptions {
    target: options.transform_options.target.clone(),
    treeshake,
    ..CompressOptions::dce()
  };

  // Oxc keeps exports during module DCE. Keeping all unused declarations would also
  // expose imports in dead functions to resolution. See internal-docs/inline-const/design.md.
  let readers = local_tdz_readers(program, &scoping);
  let protect_readers = !readers.is_empty();
  if protect_readers {
    let builder = AstBuilder::from_program(allocator, program);
    let specifiers = oxc::allocator::Vec::from_iter_in(
      readers.into_iter().map(|id| {
        let symbol = id.symbol_id();
        let reference = scoping.create_reference(Reference::new_with_symbol_id(
          NodeId::DUMMY,
          symbol,
          scoping.root_scope_id(),
          ReferenceFlags::read(),
        ));
        scoping.add_resolved_reference(symbol, reference);
        ExportSpecifier::new(
          SPAN,
          ModuleExportName::new_identifier_reference_with_reference_id(
            SPAN, id.name, reference, &builder,
          ),
          ModuleExportName::new_identifier_name(SPAN, id.name, &builder),
          ImportOrExportKind::Value,
          &builder,
        )
      }),
      &builder,
    );
    program.body.push(Statement::new_export_named_declaration(
      SPAN,
      specifiers,
      ImportOrExportKind::Value,
      &builder,
    ));
  }
  Compressor::new(allocator).dead_code_elimination_with_scoping(program, scoping, compress);
  if protect_readers {
    assert!(
      matches!(program.body.pop(), Some(Statement::ExportNamedDeclaration(export)) if export.span == SPAN),
      "module DCE must preserve the trailing export of TDZ readers"
    );
  }
}

struct FunctionDeclarationMatcher {
  pending: FxHashSet<NodeId>,
  matched: FxHashSet<NodeId>,
}

impl<'ast> VisitJs<'ast> for FunctionDeclarationMatcher {
  fn visit_statement(&mut self, stmt: &Statement<'ast>) {
    if !self.pending.is_empty() {
      walk_js::walk_statement(self, stmt);
    }
  }

  fn visit_function(&mut self, func: &Function<'ast>, flags: ScopeFlags) {
    if func.is_declaration() && self.pending.remove(&func.node_id()) {
      self.matched.insert(func.node_id());
    }
    if !self.pending.is_empty() {
      walk_js::walk_function(self, func, flags);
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

  let mut declarations = FunctionDeclarationMatcher {
    pending: not_applied_comments
      .iter()
      .filter(|comment| {
        comment.content == CommentContent::PureNotApplied
          && comment.placement == CommentPlacement::Leading
      })
      .filter_map(|comment| comment.node_id.get())
      .collect(),
    matched: FxHashSet::default(),
  };
  if !declarations.pending.is_empty() {
    declarations.visit_program(program);
  }

  not_applied_comments
    .into_iter()
    .map(|comment| {
      let span = comment.span;
      let annotation = source[span.start as usize..span.end as usize].to_string();
      let is_before_function_declaration = comment.content == CommentContent::PureNotApplied
        && comment.placement == CommentPlacement::Leading
        && comment.node_id.get().is_some_and(|id| declarations.matched.contains(&id));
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
  use oxc::span::SourceType;
  use rolldown_ecmascript::{EcmaCompiler, semantic_builder_for_transform};
  use rolldown_error::Severity;

  use super::{GlobalDefineConfig, invalid_annotation_warnings};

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

  #[test]
  fn define_pass_runs_only_when_a_define_can_match() {
    let config =
      GlobalDefineConfig::new(&[("process.env.X", "1"), ("import.meta.env", "1"), ("this.x", "1")])
        .unwrap();
    for (source, has_lazy_export, has_transform_ast_plugins, expected) in [
      ("foo();", false, false, false),
      ("const process = {}; process.env.X;", false, false, false),
      // A plugin can add nodes that are not in the source.
      ("foo();", false, true, true),
      ("export default 'this meta';", true, false, false),
      ("export default 'this meta';", true, true, true),
    ] {
      let mut ast = EcmaCompiler::parse("test.js", source, SourceType::mjs()).unwrap();
      let scoping = semantic_builder_for_transform().build(ast.program()).semantic.into_scoping();
      assert_eq!(
        config.may_match(
          &scoping,
          source.as_bytes(),
          false,
          has_lazy_export,
          has_transform_ast_plugins
        ),
        expected,
        "{source}"
      );
    }
  }
}
