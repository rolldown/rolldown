mod cjs_export_analyzer;
mod commonjs_hoist;
pub mod const_eval;
pub mod dynamic_import;
mod early_var_reads;
mod facade_reserve;
mod hmr;
pub mod impl_visit;
mod import_analyzer;
mod independent_init;
mod new_url;
mod require_usage;
pub mod stmt_eval_analyzer;
mod top_level_import_read;

pub use facade_reserve::facade_symbol_reserve;

use arcstr::ArcStr;
use const_eval::{ConstEvalCtx, eval_can_assign, try_extract_const_literal};
use oxc::ast::ast::{BindingPattern, Expression, ImportExpression};
use oxc::ast::{AstKind, ast};
use oxc::semantic::{NodeId, Reference, ScopeFlags, Scoping};
use oxc::span::SPAN;
use oxc::{
  ast::{
    Comment,
    ast::{
      ExportAllDeclaration, ExportDeclaration, ExportDefaultDeclaration, ExportFromDeclaration,
      ExportNamedDeclaration, IdentifierReference, ImportDeclaration, ModuleDeclaration, Program,
    },
  },
  ast_visit::{VisitJs, walk_js},
  semantic::{SymbolFlags, SymbolId},
  span::{GetSpan, Span},
};
use oxc_index::IndexVec;
use oxc_str::{CompactStr, JSStr};
use rolldown_common::dynamic_import_usage::{DynamicImportExportsUsage, DynamicImportUsageInfo};
use rolldown_common::{
  CommonjsHoistInfo, ConstExportMeta, ConstantValue, DeferredComputedMemberWrites,
  DeferredWriteConstant, DynamicImportExprInfo, EcmaModuleAstUsage, EcmaViewMeta, ExportsKind,
  FlatOptions, HmrInfo, ImportAttributes, ImportDeferScan, ImportKind, ImportRecordIdx,
  ImportRecordMeta, LocalExport, MemberExprProp, MemberExprRef, ModuleDefFormat, ModuleId,
  ModuleIdx, NamedImport, NewUrlReference, RawImportRecord, RequireNamedRead,
  RolldownFileUrlReference, Specifier, StmtEvalFlags, StmtInfo, StmtInfoIdx, StmtInfoMeta,
  StmtInfos, SymbolRef, SymbolRefDbForModule, SymbolRefFlags, TaggedSymbolRef, ThisExprReplaceKind,
  generate_replace_this_expr_map,
};
use rolldown_ecmascript_utils::FunctionExt;
use rolldown_error::{
  BuildDiagnostic, BuildResult, CjsExportSpan, EsmSyntaxSpan, EventKindSwitcher,
};
use rolldown_std_utils::PathExt;
use rolldown_utils::concat_string;
use rolldown_utils::ecmascript::{legitimize_identifier_name, to_usv_str};
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Cow;
use sugar_path::SugarPath;

use bitflags::bitflags;

use crate::SharedOptions;
use crate::ast_scanner::cjs_export_analyzer::CommonjsExportSymbolUsage;
use crate::ast_scanner::commonjs_hoist::CommonjsHoistAnalyzer;
use crate::ast_scanner::early_var_reads::{EarlyVarReads, RunsAt};
use crate::ast_scanner::require_usage::RequireUsage;
use crate::ast_scanner::stmt_eval_analyzer::{
  StmtEvalAnalyzer, retain_require_callees_with_unused_result,
};

bitflags! {
  #[derive(Debug, Clone, Copy, Default)]
  /// Tracks untranspiled syntax encountered during scanning.
  pub(crate) struct UntranspiledSyntax: u8 {
    const Jsx = 1 << 0;
  }
}

#[derive(Debug)]
pub struct ScanResult {
  /// Using `IndexMap` to make sure the order of the named imports always sorted by the span of the
  /// module
  pub named_imports: FxIndexMap<SymbolRef, NamedImport>,
  pub named_exports: FxHashMap<CompactStr, LocalExport>,
  /// Used to store all exports in commonjs module, why not reuse `named_exports`?
  /// Because It is legal to use commonjs exports syntax in a es module, here is an example:
  /// ```js
  /// export const foo = 1;
  /// exports.foo = 20;
  /// ```
  /// Although the `exports.foo` will just be treated as a global variable assign, if we reused
  /// `named_exports`, the `foo` will be overridden by the `exports.foo` and cause a bug(Because we
  /// may not know if it is a esm at the time, a simple case would be swap the order of two export
  /// stmt).
  pub commonjs_exports: FxHashMap<CompactStr, Vec<LocalExport>>,
  pub cjs_literal_export_names: FxIndexSet<CompactStr>,
  pub stmt_infos: StmtInfos,
  pub import_records: IndexVec<ImportRecordIdx, RawImportRecord>,
  pub default_export_ref: SymbolRef,
  /// Represents [Module Namespace Object](https://tc39.es/ecma262/#sec-module-namespace-exotic-objects)
  pub namespace_object_ref: SymbolRef,
  pub imports: FxHashMap<NodeId, ImportRecordIdx>,
  pub dummy_record_set: FxHashSet<NodeId>,
  pub exports_kind: ExportsKind,
  pub warnings: Vec<BuildDiagnostic>,
  pub errors: Vec<BuildDiagnostic>,
  pub ecma_view_meta: EcmaViewMeta,
  /// Whether the module is a commonjs module
  /// The reason why we can't reuse `cjs_exports_ident` and `cjs_module_ident` is that
  /// any `module` or `exports` in the top-level scope should be treated as a commonjs module.
  /// `cjs_exports_ident` and `cjs_module_ident` only only recorded when they are appear in
  /// lhs of AssignmentExpression
  pub ast_usage: EcmaModuleAstUsage,
  /// The span of the first top-level `await` keyword, if any. Routed into
  /// a centralized map on the link stage instead of being stored on every
  /// `EcmaView`, since top-level await is rare.
  pub tla_keyword_span: Option<Span>,
  pub symbol_ref_db: SymbolRefDbForModule,
  /// https://github.com/evanw/esbuild/blob/d34e79e2a998c21bb71d57b92b0017ca11756912/internal/js_parser/js_parser_lower_class.go#L2277-L2283
  /// used for check if current class decl symbol was referenced in its class scope
  /// We needs to record the info in ast scanner since after that the ast maybe touched, etc
  /// (naming deconflict)
  pub self_referenced_class_decl_symbol_ids: FxHashSet<SymbolId>,
  /// hashbang only works if it's literally the first character.So we need to generate it in chunk
  /// level rather than module level, or a syntax error will be raised if there are multi modules
  /// has hashbang. Storing the span of hashbang used for hashbang codegen in chunk level
  pub hashbang_range: Option<Span>,
  /// we don't know the ImportRecord related ModuleIdx yet, so use ImportRecordIdx as key
  /// temporarily
  pub dynamic_import_rec_exports_usage: FxHashMap<ImportRecordIdx, DynamicImportExportsUsage>,
  /// See `EcmaView::dynamic_import_called_names`.
  pub dynamic_import_called_names: FxHashMap<ImportRecordIdx, FxHashSet<CompactStr>>,
  /// `new URL('...', import.meta.url)`
  pub new_url_references: FxHashMap<NodeId, NewUrlReference>,
  /// See `EcmaView::namespace_in_checks`.
  pub namespace_in_checks: FxHashMap<NodeId, CompactStr>,
  /// `import.meta.ROLLDOWN_FILE_URL_<referenceId>[_<urlId>]`, one entry per occurrence.
  pub rolldown_file_url_references: Vec<RolldownFileUrlReference>,
  pub this_expr_replace_map: FxHashMap<NodeId, ThisExprReplaceKind>,
  /// See `EcmaView::cjs_this_ref`.
  pub cjs_this_ref: Option<SymbolRef>,
  pub hmr_info: HmrInfo,
  pub hmr_hot_ref: Option<SymbolRef>,
  pub directive_range: Vec<Span>,
  pub constant_export_map: FxHashMap<SymbolId, ConstExportMeta>,
  /// See `EcmaView::deferred_write_constants`.
  pub deferred_write_constants: Vec<DeferredWriteConstant>,
  /// Temporary storage for node IDs of `require()` calls in `module.exports = require(...)` patterns.
  /// Resolved to `cjs_reexport_import_record_ids` after scanning completes.
  pub cjs_reexport_require_node_ids: Vec<NodeId>,
  /// Import record indices for `module.exports = require(...)` patterns.
  pub cjs_reexport_import_record_ids: Vec<ImportRecordIdx>,
  /// See `EcmaView::import_defer_scan`.
  pub import_defer_scan: Option<Box<ImportDeferScan>>,
  /// See `EcmaView::deferred_computed_member_writes`.
  pub deferred_computed_member_writes: Option<Box<DeferredComputedMemberWrites>>,
  /// See `EcmaView::commonjs_hoist_info`.
  pub commonjs_hoist_info: Option<Box<CommonjsHoistInfo>>,
  /// See `EcmaView::require_named_reads`.
  pub require_named_reads: FxHashMap<ImportRecordIdx, Vec<RequireNamedRead>>,
}

pub struct AstScannerImmutableCtx<'me, 'ast> {
  idx: ModuleIdx,
  source: &'me ArcStr,
  module_type: ModuleDefFormat,
  id: &'me ModuleId,
  comments: &'me oxc::allocator::Vec<'me, Comment>,
  options: &'me SharedOptions,
  flat_options: FlatOptions,
  allocator: &'ast oxc::allocator::Allocator,
}

pub struct AstScanner<'me, 'ast> {
  immutable_ctx: AstScannerImmutableCtx<'me, 'ast>,
  current_stmt_info: StmtInfo,
  current_stmt_idx: StmtInfoIdx,
  result: ScanResult,
  esm_export_keyword: Option<Span>,
  esm_import_keyword: Option<Span>,
  /// cjs ident span used for emit `commonjs_variable_in_esm` warning
  cjs_exports_ident: Option<Span>,
  cjs_module_ident: Option<Span>,
  cur_class_decl: Option<SymbolId>,
  visit_path: Vec<AstKind<'ast>>,
  scope_stack: Vec<ScopeFlags>,
  /// Reused scratch buffer for building facade namespace symbol names in `add_import_record`,
  /// so each import record doesn't allocate a fresh `String` just to hand a `&str` to oxc.
  namespace_name_buf: String,
  dynamic_import_usage_info: DynamicImportUsageInfo,
  /// Node IDs of top-level `this` expressions.
  top_level_this_expr_set: FxHashSet<NodeId>,
  /// The export names that top-level `this.foo` reads name, or `None` when a top-level `this` has
  /// a use that can read any export. See `record_top_level_this_usage`.
  top_level_this_reads: Option<Vec<CompactStr>>,
  /// Whether a `this` here is the `this` of a class: the instance, or the class itself in a static
  /// member. It is true in a class element, except in a computed key, in a decorator and in a
  /// function that is not a class method, which have the `this` of their own scope.
  is_nested_this_inside_class: bool,
  /// The last top-level statement that read `this` inside a function or class.
  last_nested_this_stmt_idx: Option<StmtInfoIdx>,
  /// Used in commonjs module it self
  cjs_named_exports_usage: FxHashMap<CompactStr, CommonjsExportSymbolUsage>,
  /// `exports.f = function ...` or `exports.f = local`, with the local's symbol in the latter case.
  /// A function declaration can follow the assignment, so check its flags after the scan.
  cjs_function_exports: Vec<(SymbolRef, Option<SymbolId>)>,
  /// Root bindings that a block function can overwrite in a non-strict CommonJS wrapper.
  annex_b_writes: Vec<SymbolId>,
  /// Set when `exports` is reassigned or `module.exports` is replaced. In either
  /// case, `exports.xxx` writes may no longer target the exported object.
  has_cjs_exports_reassignment: bool,
  /// Whether the current position is at the top level (all parent scopes are block or top-level).
  is_top_level: bool,
  current_comment_idx: usize,
  untranspiled_syntax: UntranspiledSyntax,
  /// Symbol IDs of namespace imports (`import * as ns from '...'`).
  /// Used to treat property reads on namespace objects as side-effect-free.
  namespace_object_symbol_ids: FxHashSet<SymbolId>,
  /// The namespaces of `import defer * as ns from '...'`. They are also in
  /// `namespace_object_symbol_ids`. See `EcmaView::import_defer_scan`.
  deferred_namespace_symbol_ids: FxHashSet<SymbolId>,
  /// Tracks reads of root `var` bindings before their declarator runs. `None` when the module
  /// declares no root `var`.
  early_var_reads: Option<EarlyVarReads>,
  /// Start of the module-level statement being visited.
  current_stmt_start: u32,
  /// Root `let` bindings that code writes, found only with `inlineConst`. Only these can become
  /// `deferred_write_constants`. Most modules have none, so most identifier references skip
  /// `record_root_write` after one check.
  mutated_root_lets: FxHashSet<SymbolId>,
  /// Each write to a binding in `mutated_root_lets`: the symbol, the top-level statement, and
  /// whether the write runs when the module runs (it is not inside a function).
  root_writes: Vec<(SymbolId, StmtInfoIdx, bool)>,
  /// Literal bindings that `add_constant_symbol` rejected only because code writes them.
  mutated_constant_candidates: Vec<(SymbolId, ConstExportMeta)>,
  /// Top-level functions that are side-effect free but not declared with `export`, keyed by
  /// symbol. The value is `true` when only the `@__NO_SIDE_EFFECTS__` annotation makes them
  /// side-effect free. See [`Self::collect_side_effect_free_functions`].
  side_effect_free_functions: FxHashMap<SymbolId, bool>,
  /// The CommonJS hoisting analysis. It is `None` when `onDemandWrapping.commonjs` is off, so
  /// that the option costs nothing when it is off.
  commonjs_hoist: Option<Box<CommonjsHoistAnalyzer>>,
  require_usage: RequireUsage,
  /// The node IDs of the `require` callees of the calls with an import record in the current
  /// statement, or `None` when the build does not tree-shake CommonJS.
  /// See [`Self::mark_require_only_side_effect`].
  current_stmt_require_callees: Option<Vec<NodeId>>,
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  fn literal_cjs_export(&self, node: &ast::AssignmentExpression<'ast>) -> Option<CompactStr> {
    let member = node.left.as_member_expression()?;
    if node.operator != ast::AssignmentOperator::Assign
      || node.span.start != member.object().span().start
    {
      return None;
    }
    match member {
      ast::MemberExpression::StaticMemberExpression(member) => {
        let name = member.property.name.as_str();
        (member.property.span.source_text(self.immutable_ctx.source) == name).then(|| name.into())
      }
      ast::MemberExpression::ComputedMemberExpression(member) => {
        let Expression::StringLiteral(name) = &member.expression else { return None };
        let start = member.object.span().end;
        let prefix = Span::new(start, name.span.start).source_text(self.immutable_ctx.source);
        let comments = self.immutable_ctx.comments;
        let direct = prefix.match_indices('(').all(|(offset, _)| {
          let position = start + u32::try_from(offset).unwrap();
          let next = comments.partition_point(|comment| comment.span.end <= position);
          comments.get(next).is_some_and(|comment| comment.span.start <= position)
        });
        name.value.as_str().filter(|_| direct).map(CompactStr::from)
      }
      ast::MemberExpression::PrivateFieldExpression(_) => None,
    }
  }

  #[expect(clippy::too_many_arguments)]
  pub fn new(
    idx: ModuleIdx,
    scoping: Scoping,
    facade_symbol_reserve: u32,
    repr_name: &'me str,
    module_type: ModuleDefFormat,
    source: &'me ArcStr,
    file_path: &'me ModuleId,
    comments: &'me oxc::allocator::Vec<'me, Comment>,
    options: &'me SharedOptions,
    allocator: &'ast oxc::allocator::Allocator,
    flat_options: FlatOptions,
  ) -> Self {
    let root_scope_id = scoping.root_scope_id();
    let mut symbol_ref_db =
      SymbolRefDbForModule::new(scoping, idx, root_scope_id, facade_symbol_reserve);
    // This is used for converting "export default foo;" => "var default_symbol = foo;"
    let legitimized_repr_name = legitimize_identifier_name(repr_name);
    let default_export_ref = symbol_ref_db
      .create_facade_root_symbol_ref(&concat_string!(legitimized_repr_name, "_default"));

    let name = concat_string!(legitimized_repr_name, "_exports");
    let namespace_object_ref = symbol_ref_db.create_facade_root_symbol_ref(&name);

    let hmr_hot_ref = options.experimental.dev_mode.as_ref().map(|_| {
      symbol_ref_db.create_facade_root_symbol_ref(&concat_string!(legitimized_repr_name, "_hot"))
    });

    let result = ScanResult {
      named_imports: FxIndexMap::default(),
      named_exports: FxHashMap::default(),
      stmt_infos: StmtInfos::new(),
      import_records: IndexVec::new(),
      default_export_ref,
      namespace_object_ref,
      imports: FxHashMap::default(),
      exports_kind: ExportsKind::None,
      warnings: Vec::new(),
      errors: Vec::new(),
      ast_usage: EcmaModuleAstUsage::empty()
        .union(EcmaModuleAstUsage::AllStaticExportPropertyAccess),
      tla_keyword_span: None,
      symbol_ref_db,
      self_referenced_class_decl_symbol_ids: FxHashSet::default(),
      hashbang_range: None,
      dynamic_import_rec_exports_usage: FxHashMap::default(),
      dynamic_import_called_names: FxHashMap::default(),
      new_url_references: FxHashMap::default(),
      namespace_in_checks: FxHashMap::default(),
      rolldown_file_url_references: Vec::new(),
      this_expr_replace_map: FxHashMap::default(),
      cjs_this_ref: None,
      hmr_info: HmrInfo::default(),
      hmr_hot_ref,
      directive_range: vec![],
      dummy_record_set: FxHashSet::default(),
      commonjs_exports: FxHashMap::default(),
      cjs_literal_export_names: FxIndexSet::default(),
      constant_export_map: FxHashMap::default(),
      deferred_write_constants: Vec::new(),
      ecma_view_meta: EcmaViewMeta::default(),
      cjs_reexport_require_node_ids: Vec::new(),
      import_defer_scan: None,
      deferred_computed_member_writes: None,
      cjs_reexport_import_record_ids: Vec::new(),
      commonjs_hoist_info: None,
      require_named_reads: FxHashMap::default(),
    };

    // HMR keeps every module behind its own registration code, so dev mode never hoists.
    let commonjs_hoist = (options.experimental.is_commonjs_hoisting_enabled()
      && !options.is_dev_mode_enabled())
    .then(Box::default);

    Self {
      immutable_ctx: AstScannerImmutableCtx {
        allocator,
        idx,
        source,
        module_type,
        id: file_path,
        comments,
        options,
        flat_options,
      },
      current_stmt_info: StmtInfo::default(),
      current_stmt_idx: StmtInfos::NAMESPACE_STMT_IDX,
      result,
      esm_export_keyword: None,
      esm_import_keyword: None,
      cjs_module_ident: None,
      cjs_exports_ident: None,
      cur_class_decl: None,
      visit_path: vec![],
      scope_stack: vec![],
      namespace_name_buf: String::new(),
      dynamic_import_usage_info: DynamicImportUsageInfo::default(),
      top_level_this_expr_set: FxHashSet::default(),
      top_level_this_reads: Some(Vec::new()),
      is_nested_this_inside_class: false,
      last_nested_this_stmt_idx: None,
      cjs_named_exports_usage: FxHashMap::from_iter([(
        "__esModule".into(),
        CommonjsExportSymbolUsage { read: 0, write: 0, bailout: true },
      )]),
      cjs_function_exports: Vec::new(),
      annex_b_writes: Vec::new(),
      has_cjs_exports_reassignment: false,
      is_top_level: false,
      current_comment_idx: 0,
      untranspiled_syntax: UntranspiledSyntax::empty(),
      namespace_object_symbol_ids: FxHashSet::default(),
      deferred_namespace_symbol_ids: FxHashSet::default(),
      early_var_reads: None,
      current_stmt_start: 0,
      mutated_root_lets: FxHashSet::default(),
      root_writes: Vec::new(),
      mutated_constant_candidates: Vec::new(),
      side_effect_free_functions: FxHashMap::default(),
      commonjs_hoist,
      require_usage: RequireUsage::new(options.treeshake.commonjs_require_usage()),
      current_stmt_require_callees: (options.treeshake.is_some() && options.treeshake.commonjs())
        .then(Vec::new),
    }
  }

  /// including such scenario:
  /// ```js
  /// class T {
  ///   [await foo]() {}
  /// }
  ///
  /// await foo;
  /// {
  ///   await foo;
  /// }
  /// for await (const let value of list) {
  /// }
  /// ```
  pub fn is_valid_tla_scope(&self) -> bool {
    self.scope_stack.iter().rev().all(|flag| !flag.is_var() || flag.is_top())
  }

  pub fn is_root_scope(&self) -> bool {
    self.scope_stack.iter().rev().all(|flag| flag.is_top())
  }

  pub fn scan(mut self, program: &Program<'ast>) -> BuildResult<ScanResult> {
    if self.immutable_ctx.flat_options.inline_const_enabled() {
      let scoping = self.result.symbol_ref_db.scoping();
      self.mutated_root_lets = scoping
        .get_bindings(scoping.root_scope_id())
        .values()
        .copied()
        .filter(|symbol_id| {
          let flags = scoping.symbol_flags(*symbol_id);
          flags.contains(SymbolFlags::BlockScopedVariable)
            && !flags.is_const_variable()
            && scoping.symbol_is_mutated(*symbol_id)
        })
        .collect();
    }
    self.visit_program(program);
    let mut exports_kind = ExportsKind::None;

    // A top-level `await` is never valid in CommonJS, so it makes the module ESM like `export`.
    let esm_syntax = self
      .esm_export_keyword
      .map(EsmSyntaxSpan::Export)
      .or_else(|| self.result.tla_keyword_span.map(EsmSyntaxSpan::TopLevelAwait));
    if let Some(esm_syntax) = esm_syntax {
      exports_kind = ExportsKind::Esm;
      if let Some(start) = self.cjs_module_ident {
        self.result.warnings.push(
          BuildDiagnostic::commonjs_variable_in_esm(
            self.immutable_ctx.id.to_string(),
            self.immutable_ctx.source.clone(),
            esm_syntax,
            CjsExportSpan::Module(start),
          )
          .with_severity_warning(),
        );
      }
      if let Some(start) = self.cjs_exports_ident {
        self.result.warnings.push(
          BuildDiagnostic::commonjs_variable_in_esm(
            self.immutable_ctx.id.to_string(),
            self.immutable_ctx.source.clone(),
            esm_syntax,
            CjsExportSpan::Exports(start),
          )
          .with_severity_warning(),
        );
      }
    } else if self.result.ast_usage.intersects(EcmaModuleAstUsage::ModuleOrExports)
      || self.result.ast_usage.contains(EcmaModuleAstUsage::TopLevelReturn)
    {
      exports_kind = ExportsKind::CommonJs;
    } else {
      // TODO(hyf0): Should add warnings if the module type doesn't satisfy the exports kind.
      match self.immutable_ctx.module_type {
        ModuleDefFormat::Cjs | ModuleDefFormat::CjsPackageJson | ModuleDefFormat::Cts => {
          exports_kind = ExportsKind::CommonJs;
        }
        ModuleDefFormat::EsmMjs | ModuleDefFormat::EsmPackageJson | ModuleDefFormat::EsmMts => {
          exports_kind = ExportsKind::Esm;
        }
        ModuleDefFormat::Unknown => {
          if self.esm_import_keyword.is_some() {
            exports_kind = ExportsKind::Esm;
          }
        }
      }
    }
    // Filtering out all facade export like `exports.test = 1`,
    // It is legal to use commonjs exports syntax in a es module, although
    // they will be treated as normal global variable assign.
    if matches!(exports_kind, ExportsKind::Esm) {
      self.result.commonjs_exports.clear();
      // A global write is a side effect, and its order matters.
      // See internal-docs/commonjs-require-tracking/design.md.
      if self.result.ast_usage.intersects(EcmaModuleAstUsage::ModuleOrExports) {
        for stmt_info in self.result.stmt_infos.iter_mut() {
          if stmt_info.eval_flags.contains(StmtEvalFlags::PureCjs) {
            stmt_info.eval_flags.insert(StmtEvalFlags::UnknownSideEffect);
            stmt_info.meta.remove(StmtInfoMeta::RequireOnlySideEffect);
            self.result.ecma_view_meta.insert(EcmaViewMeta::ExecutionOrderSensitive);
          }
        }
      }
    }

    // https://github.com/evanw/esbuild/blob/d34e79e2a998c21bb71d57b92b0017ca11756912/internal/js_parser/js_parser.go#L12551-L12604
    // Since AstScan is immutable, we defer transformation in module finalizer
    if !self.top_level_this_expr_set.is_empty() {
      self.result.this_expr_replace_map = generate_replace_this_expr_map(
        &self.top_level_this_expr_set,
        if exports_kind.is_commonjs() {
          // Top-level `this` is the module's exports object, an implicit `exports` reference.
          // See internal-docs/linking/determine-module-exports-kind/implementation.md.
          self.result.ast_usage.insert(EcmaModuleAstUsage::ExportsRef);
          // The code can read exports through it. See `record_top_level_this_usage`.
          match self.top_level_this_reads.take() {
            Some(names) => {
              for name in names {
                self.cjs_named_exports_usage.entry(name).or_default().read += 1;
              }
            }
            None => {
              self.result.ast_usage.insert(EcmaModuleAstUsage::UnknownExportsRead);
            }
          }
          self.result.cjs_this_ref =
            Some(self.result.symbol_ref_db.create_facade_root_symbol_ref("this"));
          ThisExprReplaceKind::Exports
        } else {
          ThisExprReplaceKind::Context
        },
      );
    }

    self.result.exports_kind = exports_kind;

    // Resolve CJS re-export require node IDs to import record indices.
    self.result.cjs_reexport_import_record_ids = self
      .result
      .cjs_reexport_require_node_ids
      .iter()
      .filter_map(|node_id| self.result.imports.get(node_id).copied())
      .collect();

    if exports_kind.is_commonjs() {
      self.record_cjs_function_exports(program);
    }
    // Copy `NeverReadsThis` to require aliases after accounting for Annex B writes.
    self.finalize_require_usage();

    // If some commonjs module facade exports was used locally, we need to explicitly mark them as
    // has side effects, so that they should not be removed in linking stage.
    let mut bailout_inlined_cjs_exports_symbol_ids = FxHashSet::default();
    for (name, usage) in &self.cjs_named_exports_usage {
      if let Some(resolved_list) = self.result.commonjs_exports.get(name) {
        for resolved in resolved_list {
          if !usage.can_be_removed() {
            let stmt_info_idx_list =
              self.result.stmt_infos.declared_stmts_by_symbol(&resolved.referenced).to_vec();
            for idx in stmt_info_idx_list {
              self.result.stmt_infos[idx].eval_flags |= StmtEvalFlags::UnknownSideEffect;
              // The side effect does not come from a `require()` call any more.
              self.result.stmt_infos[idx].meta.remove(StmtInfoMeta::RequireOnlySideEffect);
            }
          }
          if !usage.can_be_inlined() {
            bailout_inlined_cjs_exports_symbol_ids.insert(resolved.referenced.symbol);
          }
        }
      }
    }

    // For cjs module with hmr enabled, bundler will generates code that references `module`.
    // https://github.com/rolldown/rolldown/issues/4129
    //
    // Even if a cjs module doesn't export anything, the correct `module` reference in module scope
    // still needs to be registered with the HMR runtime.
    //
    // Following cases need to be registered:
    // - `ExportsKind::None` (no exports)
    // - `ExportsKind::CommonJs` (commonjs module)
    if self.immutable_ctx.options.is_dev_mode_enabled()
      && matches!(exports_kind, ExportsKind::None | ExportsKind::CommonJs)
    {
      self.result.ast_usage.insert(EcmaModuleAstUsage::ModuleRef);
    }

    // Reassigning `exports` or `module.exports` breaks their aliasing, so values
    // assigned to `exports.xxx` cannot be assumed to be exported constants.
    if self.has_cjs_exports_reassignment {
      for exports in self.result.commonjs_exports.values() {
        for local_export in exports {
          bailout_inlined_cjs_exports_symbol_ids.insert(local_export.referenced.symbol);
        }
      }
    }

    if let Some(hoist) = &self.commonjs_hoist {
      // The usage counter above does not know if a write can be skipped. The hoisting analysis
      // also covers writes through `module.exports` facades.
      for name in hoist.names_with_unsafe_constants() {
        let facades = self.result.commonjs_exports.get(name).into_iter().flatten();
        for local_export in
          facades.chain(hoist.module_exports_facades().get(name).into_iter().flatten())
        {
          bailout_inlined_cjs_exports_symbol_ids.insert(local_export.referenced.symbol);
        }
      }
    }
    self.result.commonjs_hoist_info =
      self.finish_commonjs_hoist_analysis(exports_kind.is_commonjs());

    // A `var` read before its declarator runs holds `undefined` there and its initializer later.
    if let Some(early_var_reads) = self.early_var_reads.take() {
      let read_early = early_var_reads.finish(self.result.symbol_ref_db.scoping());
      for symbol_id in read_early {
        self
          .result
          .symbol_ref_db
          .flags
          .entry(symbol_id)
          .or_default()
          .insert(SymbolRefFlags::ReadBeforeAssigned);
      }
    }

    self.result.constant_export_map.retain(|symbol_id, constant_meta| {
      (constant_meta.commonjs_export && !bailout_inlined_cjs_exports_symbol_ids.contains(symbol_id))
        || self.result.symbol_ref_db.flags.get(symbol_id).is_some_and(|flag| {
          flag.contains(SymbolRefFlags::IsNotReassigned)
            && !flag.contains(SymbolRefFlags::ReadBeforeAssigned)
        })
    });
    self.collect_deferred_write_constants();

    if cfg!(debug_assertions) {
      use rustc_hash::FxHashSet;
      let mut scanned_symbols_in_root_scope = self
        .result
        .stmt_infos
        .iter()
        .flat_map(|stmt_info| {
          stmt_info.declared_symbols.iter().map(rolldown_common::TaggedSymbolRef::inner)
        })
        .collect::<FxHashSet<_>>();
      for (name, symbol_id) in self
        .result
        .symbol_ref_db
        .scoping()
        .get_bindings(self.result.symbol_ref_db.scoping().root_scope_id())
      {
        let symbol_ref: SymbolRef = (self.immutable_ctx.idx, *symbol_id).into();
        let scope_id = self.result.symbol_ref_db.symbol_scope_id(*symbol_id);
        if !scanned_symbols_in_root_scope.remove(&symbol_ref) {
          Err(anyhow::format_err!(
            "Symbol ({name:?}, {symbol_id:?}, {scope_id:?}) is declared in the top-level scope but doesn't get scanned by the scanner",
          ))?;
        }
      }
    }
    Ok(self.result)
  }

  fn set_esm_export_keyword(&mut self, span: Span) {
    self.esm_export_keyword.get_or_insert(span);
  }

  fn declare_normal_symbol_ref(&mut self, id: SymbolId) {
    self
      .current_stmt_info
      .declared_symbols
      .push(TaggedSymbolRef::normal((self.immutable_ctx.idx, id).into()));
  }

  fn declare_link_only_symbol_ref(&mut self, id: SymbolId) {
    self
      .current_stmt_info
      .declared_symbols
      .push(TaggedSymbolRef::link_only((self.immutable_ctx.idx, id).into()));
  }

  fn get_root_binding(&self, name: &str) -> Option<SymbolId> {
    self.result.symbol_ref_db.scoping().get_root_binding(name.into())
  }

  /// `is_dummy` means if it the import record is created during ast transformation.
  ///
  /// `import_expression_node_id` - The AST node ID of the ImportExpression node,
  /// required for dynamic imports to track their position for optimization purposes.
  /// Should be `None` for static imports and `Some(node_id)` for dynamic imports.
  fn add_import_record(
    &mut self,
    module_request: &str,
    kind: ImportKind,
    span: Span,
    importer_span: Span,
    init_meta: ImportRecordMeta,
    import_expression_node_id: Option<NodeId>,
  ) -> ImportRecordIdx {
    // If 'foo' in `import ... from 'foo'` is finally a commonjs module, we will convert the import statement
    // to `var import_foo = __toESM(require_foo())`, so we create a symbol for `import_foo` here. Notice that we
    // just create the symbol. If the symbol is finally used would be determined in the linking stage.
    self.namespace_name_buf.clear();
    self.namespace_name_buf.push_str("#LOCAL_NAMESPACE_IN_");
    self.namespace_name_buf.push_str(itoa::Buffer::new().format(self.current_stmt_idx.raw()));
    self.namespace_name_buf.push('#');
    let namespace_ref: SymbolRef =
      self.result.symbol_ref_db.create_facade_root_symbol_ref(&self.namespace_name_buf);
    let rec = RawImportRecord::new(
      CompactStr::from(module_request),
      kind,
      namespace_ref,
      span,
      importer_span,
      // The first index stmt is reserved for the facade statement that constructs Module Namespace
      // Object
      import_expression_node_id.map(|node_id| {
        Box::new(DynamicImportExprInfo { stmt_info_idx: self.current_stmt_idx, node_id })
      }),
    )
    .with_meta(init_meta);

    let id = self.result.import_records.push(rec);
    self.current_stmt_info.import_records.push(id);
    id
  }

  fn add_with_clause(&mut self, record_idx: ImportRecordIdx, with_clause: &ast::WithClause) {
    if matches!(with_clause.keyword, ast::WithClauseKeyword::Assert)
      && self.immutable_ctx.options.checks.contains(EventKindSwitcher::DeprecatedImportAssertion)
    {
      // The span of the clause starts at its `{`, so widen it to the keyword.
      let source = self.immutable_ctx.source;
      let start = source[..with_clause.span.start as usize]
        .rfind("assert")
        .and_then(|start| u32::try_from(start).ok())
        .unwrap_or(with_clause.span.start);
      self.result.warnings.push(
        BuildDiagnostic::deprecated_import_assertion(
          self.immutable_ctx.id.to_string(),
          source.clone(),
          Span::new(start, with_clause.span.end),
        )
        .with_severity_warning(),
      );
    }
    self.result.import_records[record_idx].attributes =
      ImportAttributes::from_with_clause(with_clause);
  }

  fn add_named_import(
    &mut self,
    local: SymbolId,
    imported: &str,
    record_idx: ImportRecordIdx,
    span_imported: Span,
  ) {
    self.result.named_imports.insert(
      (self.immutable_ctx.idx, local).into(),
      NamedImport {
        imported: CompactStr::new(imported).into(),
        imported_as: (self.immutable_ctx.idx, local).into(),
        span_imported,
        record_idx,
      },
    );
  }

  fn add_star_import(&mut self, local: SymbolId, record_idx: ImportRecordIdx, span_imported: Span) {
    self.result.named_imports.insert(
      (self.immutable_ctx.idx, local).into(),
      NamedImport {
        imported: Specifier::Star,
        imported_as: (self.immutable_ctx.idx, local).into(),
        record_idx,
        span_imported,
      },
    );
    self.namespace_object_symbol_ids.insert(local);
    if self.result.import_records[record_idx].is_defer_phase() {
      self.deferred_namespace_symbol_ids.insert(local);
    }
  }

  fn add_local_export(&mut self, export_name: &str, local: SymbolId, span: Span) {
    let symbol_ref: SymbolRef = (self.immutable_ctx.idx, local).into();

    // A repeated `var` declaration assigns without a write reference.
    let is_reassigned =
      self.result.symbol_ref_db.get_resolved_references(local).any(Reference::is_write)
        || !self.result.symbol_ref_db.scoping().symbol_redeclarations(local).is_empty();

    let ref_flags = symbol_ref.flags_mut(&mut self.result.symbol_ref_db);
    if !is_reassigned {
      ref_flags.insert(SymbolRefFlags::IsNotReassigned);
    }

    self.result.named_exports.insert(
      export_name.into(),
      LocalExport {
        referenced: (self.immutable_ctx.idx, local).into(),
        span,
        came_from_commonjs: false,
      },
    );
  }

  /// Called after visiting a top-level statement that reads no `this` inside a function or class.
  /// See internal-docs/code-splitting/implementation.md.
  fn mark_functions_never_reading_this(&mut self, stmt: &ast::Statement<'ast>) {
    // A direct `eval` can read `this`, or reassign a binding without a write reference.
    if self.result.symbol_ref_db.scoping().root_scope_flags().contains_direct_eval() {
      return;
    }
    let declaration = match stmt {
      ast::Statement::ExportDeclaration(decl) => Some(&decl.declaration),
      ast::Statement::ExportDefaultDeclaration(decl) => {
        match &decl.declaration {
          ast::ExportDefaultDeclarationKind::FunctionDeclaration(func) => {
            if let Some(id) = &func.id {
              self.mark_never_reads_this(id.symbol_id());
            } else {
              self.mark_default_export_never_reads_this();
            }
          }
          declaration
            if matches!(
              declaration.as_expression().map(indirect_value),
              Some(Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_))
            ) =>
          {
            self.mark_default_export_never_reads_this();
          }
          _ => {}
        }
        return;
      }
      ast::Statement::ExpressionStatement(expr_stmt) => {
        self.mark_commonjs_export_never_reads_this(&expr_stmt.expression);
        return;
      }
      _ => stmt.as_declaration(),
    };
    match declaration {
      Some(ast::Declaration::FunctionDeclaration(func)) => {
        if let Some(id) = &func.id {
          self.mark_never_reads_this(id.symbol_id());
        }
      }
      Some(ast::Declaration::VariableDeclaration(var_decl)) => {
        for decl in &var_decl.declarations {
          if let BindingPattern::BindingIdentifier(id) = &decl.id
            && matches!(
              decl.init.as_ref().map(indirect_value),
              Some(Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_))
            )
          {
            self.mark_never_reads_this(id.symbol_id());
          }
        }
      }
      _ => {}
    }
  }

  fn mark_never_reads_this(&mut self, symbol_id: SymbolId) {
    let scoping = self.result.symbol_ref_db.scoping();
    // A repeated `var` declaration assigns without a write reference.
    if scoping.symbol_redeclarations(symbol_id).is_empty()
      && !scoping.get_resolved_references(symbol_id).any(Reference::is_write)
    {
      let symbol_ref: SymbolRef = (self.immutable_ctx.idx, symbol_id).into();
      symbol_ref.flags_mut(&mut self.result.symbol_ref_db).insert(SymbolRefFlags::NeverReadsThis);
    }
  }

  /// The binding of an anonymous default export has no name, so no code can reassign it.
  fn mark_default_export_never_reads_this(&mut self) {
    self
      .result
      .default_export_ref
      .flags_mut(&mut self.result.symbol_ref_db)
      .insert(SymbolRefFlags::NeverReadsThis);
  }

  /// Called after visiting a top-level statement. Marks the statement with `RequireOnlySideEffect`
  /// when its only unknown side effect comes from `require()` calls that have an import record.
  /// See internal-docs/commonjs-require-tracking/implementation.md.
  fn mark_require_only_side_effect(&mut self, stmt: &ast::Statement<'ast>) {
    let Some(callees) = &mut self.current_stmt_require_callees else {
      return;
    };
    if callees.is_empty() {
      return;
    }
    let flags = self.current_stmt_info.eval_flags;
    if flags.contains(StmtEvalFlags::UnknownSideEffect) {
      // Another use of a `require()` result can run code of the required module.
      retain_require_callees_with_unused_result(stmt, callees);
      if !callees.is_empty() {
        // The visit added the constants of this statement, and a statement must not see its own
        // constants. Thus this analysis uses no constants, which can only add side effects.
        let relaxed_flags = StmtEvalAnalyzer::new(
          &self.result.symbol_ref_db.ast_scopes,
          self.immutable_ctx.flat_options,
          self.immutable_ctx.options,
          None,
          Some(&self.namespace_object_symbol_ids),
          None,
        )
        .with_deferred_namespaces(&self.deferred_namespace_symbol_ids)
        .with_resolved_require_callees(callees)
        .analyze_stmt(stmt)
        .tree_shaking_flags();
        // A `PureCjs` difference means that one analysis stopped early. Keep the statement then.
        if relaxed_flags == flags.difference(StmtEvalFlags::UnknownSideEffect) {
          self.current_stmt_info.meta.insert(StmtInfoMeta::RequireOnlySideEffect);
        }
      }
    }
    callees.clear();
  }

  /// Record `export { [imported] as [export_name] } from ...` statement.
  ///
  /// Notice that we will pretend
  /// ```js
  /// export { [imported] as [export_name] } from '...'
  /// ```
  /// to be
  /// ```js
  /// import { [imported] as [generated] } from '...'
  /// export { [generated] as [export_name] }
  /// ```
  /// Reasons are:
  /// - No extra logic for dealing with re-exports concept.
  /// - Cjs compatibility. We need a [generated] binding to holds the value reexport from commonjs. For example
  /// ```js
  /// export { foo } from 'commonjs'
  /// ```
  /// would be converted to
  /// ```js
  /// const import_commonjs = __toESM(require_commonjs())
  /// const [generated] = import_commonjs.foo
  /// export { [generated] as foo }
  /// ```
  /// `export { foo } from 'commonjs'` would be converted to `const import_commonjs = require()` in the linking stage.
  fn add_re_export(
    &mut self,
    export_name: &str,
    imported: &str,
    record_idx: ImportRecordIdx,
    span_imported: Span,
  ) {
    // We will pretend `export { [imported] as [export_name] }` to be `import `
    let ident = if export_name == "default" {
      let importee_repr =
        self.result.import_records[record_idx].module_request.as_path().representative_file_name();
      let importee_repr = legitimize_identifier_name(&importee_repr);
      Cow::Owned(concat_string!(importee_repr, "_default"))
    } else {
      // the export_name could be a string literal
      legitimize_identifier_name(export_name)
    };
    let generated_imported_as_ref =
      self.result.symbol_ref_db.create_facade_root_symbol_ref(ident.as_ref());

    self
      .current_stmt_info
      .declared_symbols
      .push(rolldown_common::TaggedSymbolRef::normal(generated_imported_as_ref));
    let name_import = NamedImport {
      imported: imported.into(),
      imported_as: generated_imported_as_ref,
      record_idx,
      span_imported,
    };
    self.result.named_exports.insert(
      export_name.into(),
      LocalExport {
        referenced: generated_imported_as_ref,
        span: name_import.span_imported,
        came_from_commonjs: false,
      },
    );
    self.result.named_imports.insert(generated_imported_as_ref, name_import);
  }

  fn add_star_re_export(
    &mut self,
    export_name: &str,
    record_idx: ImportRecordIdx,
    span_for_export_name: Span,
  ) {
    let generated_imported_as_ref = self
      .result
      .symbol_ref_db
      .create_facade_root_symbol_ref(legitimize_identifier_name(export_name).as_ref());
    self
      .current_stmt_info
      .declared_symbols
      .push(rolldown_common::TaggedSymbolRef::normal(generated_imported_as_ref));
    let name_import = NamedImport {
      imported: Specifier::Star,
      span_imported: span_for_export_name,
      imported_as: generated_imported_as_ref,
      record_idx,
    };

    self.result.named_exports.insert(
      export_name.into(),
      LocalExport {
        referenced: generated_imported_as_ref,
        span: name_import.span_imported,
        came_from_commonjs: false,
      },
    );
    self.result.named_imports.insert(generated_imported_as_ref, name_import);
  }

  fn scan_export_all_decl(&mut self, decl: &ExportAllDeclaration) {
    let id = self.add_import_record(
      &to_usv_str(decl.source.value),
      ImportKind::Import,
      decl.source.span(),
      decl.span,
      if decl.source.span().is_empty() {
        ImportRecordMeta::IsUnspannedImport
      } else {
        ImportRecordMeta::empty()
      },
      None,
    );
    if let Some(exported) = &decl.exported {
      // export * as ns from '...'
      self.add_star_re_export(exported.name().as_str(), id, decl.span);
      self.result.import_records[id].meta.insert(ImportRecordMeta::IsReExportOnly);
    } else {
      // export * from '...'
      self.result.import_records[id].meta.insert(ImportRecordMeta::IsExportStar);
      self.result.ecma_view_meta.insert(EcmaViewMeta::HasStarExport);
    }
    self.result.imports.insert(decl.node_id(), id);
    if let Some(ref with_clause) = decl.with_clause {
      self.add_with_clause(id, with_clause);
    }
  }

  fn visit_function_decl(&mut self, it: &ast::Function<'ast>, flags: oxc::semantic::ScopeFlags) {
    // Annex B block functions can assign to an outer `var` or function without a write
    // reference. The wrapper can omit even an explicit module-level 'use strict'.
    // See internal-docs/linking/commonjs-import-calls/implementation.md.
    if !self.is_root_scope()
      && self.is_valid_tla_scope()
      && !it.r#async
      && !it.generator
      && let Some(id) = &it.id
      && let Some(root) = self.get_root_binding(id.name.as_str())
      && !self.result.symbol_ref_db.scoping().symbol_flags(root).is_block_scoped()
    {
      self.annex_b_writes.push(root);
    }
    self.current_stmt_info.meta.insert(StmtInfoMeta::KeepNamesType);
    self.walk_function_with_own_this(it, flags);
  }

  /// A function has its own `this`, also in a class element. Only a class method gets the `this`
  /// of the class.
  pub fn walk_function_with_own_this(&mut self, it: &ast::Function<'ast>, flags: ScopeFlags) {
    let pre_is_nested_this_inside_class = self.is_nested_this_inside_class;
    if !matches!(self.visit_path.last(), Some(AstKind::MethodDefinition(_))) {
      self.is_nested_this_inside_class = false;
    }
    walk_js::walk_function(self, it, flags);
    self.is_nested_this_inside_class = pre_is_nested_this_inside_class;
  }

  fn visit_class_decl(&mut self, it: &ast::Class<'ast>) {
    let previous_class_decl_id = self.cur_class_decl.take();
    self.cur_class_decl = self.get_class_id(it);
    self.current_stmt_info.meta.insert(StmtInfoMeta::KeepNamesType);
    walk_js::walk_class(self, it);
    self.cur_class_decl = previous_class_decl_id;
  }

  fn scan_export_from_decl(&mut self, decl: &ExportFromDeclaration<'ast>) {
    let source = &decl.source;
    let record_idx = self.add_import_record(
      &to_usv_str(source.value),
      ImportKind::Import,
      source.span(),
      decl.span,
      if source.span().is_empty() {
        ImportRecordMeta::IsUnspannedImport
      } else {
        ImportRecordMeta::empty()
      },
      None,
    );
    decl.specifiers.iter().for_each(|spec| {
      self.add_re_export(
        spec.exported.name().as_str(),
        spec.local.name().as_str(),
        record_idx,
        spec.local.span(),
      );
    });
    if let Some(ref with_clause) = decl.with_clause {
      self.add_with_clause(record_idx, with_clause);
    }
    self.result.imports.insert(decl.node_id(), record_idx);
    self.result.import_records[record_idx].meta.insert(ImportRecordMeta::IsReExportOnly);
  }

  fn scan_export_named_decl(&mut self, decl: &ExportNamedDeclaration<'ast>) {
    decl.specifiers.iter().for_each(|spec| {
      if let Some(local_symbol_id) = self.get_root_binding(spec.local.name().as_str()) {
        self.add_local_export(spec.exported.name().as_str(), local_symbol_id, spec.span);
        self.mark_exported_side_effect_free_function(local_symbol_id);
      }
    });
  }

  /// Collects the top-level functions that are side-effect free (empty body or
  /// `@__NO_SIDE_EFFECTS__`) but not declared with `export`, so that a later `export { fn }` or
  /// `export default fn` can mark them the same way `export function fn` is marked.
  fn collect_side_effect_free_functions(&mut self, program: &Program<'ast>) {
    for stmt in &program.body {
      match stmt {
        ast::Statement::FunctionDeclaration(fn_decl) => {
          if let Some(id) = &fn_decl.id
            && let Some(is_pure_annotation_only) =
              side_effect_free_function_kind(fn_decl.is_side_effect_free(), fn_decl.pure)
          {
            self.side_effect_free_functions.insert(id.symbol_id(), is_pure_annotation_only);
          }
        }
        ast::Statement::VariableDeclaration(var_decl) => {
          for decl in &var_decl.declarations {
            let BindingPattern::BindingIdentifier(binding) = &decl.id else { continue };
            let kind = match decl.init.as_ref().map(indirect_value) {
              Some(Expression::FunctionExpression(func)) => {
                side_effect_free_function_kind(func.is_side_effect_free(), func.pure)
              }
              Some(Expression::ArrowFunctionExpression(func)) => {
                side_effect_free_function_kind(func.is_side_effect_free(), func.pure)
              }
              _ => None,
            };
            if let Some(is_pure_annotation_only) = kind {
              self.side_effect_free_functions.insert(binding.symbol_id(), is_pure_annotation_only);
            }
          }
        }
        _ => {}
      }
    }
  }

  fn mark_exported_side_effect_free_function(&mut self, symbol_id: SymbolId) {
    let Some(&is_pure_annotation_only) = self.side_effect_free_functions.get(&symbol_id) else {
      return;
    };
    // A repeated `var` declaration can replace the function without a write reference.
    if !self.result.symbol_ref_db.scoping().symbol_redeclarations(symbol_id).is_empty() {
      return;
    }
    self.mark_side_effect_free_function(
      symbol_id,
      is_pure_annotation_only,
      SymbolRefFlags::ExportedSeparately,
    );
  }

  /// Marks a top-level function binding side-effect free, with `extra_flags`. Direct `eval` can
  /// replace a `let`, a `var` or a function declaration without a write reference, which
  /// `IsNotReassigned` cannot see, so such a binding is not marked.
  fn mark_side_effect_free_function(
    &mut self,
    symbol_id: SymbolId,
    is_pure_annotation_only: bool,
    extra_flags: SymbolRefFlags,
  ) {
    if eval_can_assign(self.result.symbol_ref_db.scoping(), symbol_id) {
      return;
    }
    self.result.ecma_view_meta.insert(EcmaViewMeta::TopExportedSideEffectsFreeFunction);
    let flags = self.result.symbol_ref_db.flags.entry(symbol_id).or_default();
    flags.insert(SymbolRefFlags::SideEffectsFreeFunction | extra_flags);
    if is_pure_annotation_only {
      flags.insert(SymbolRefFlags::PureAnnotationOnly);
    }
  }

  fn scan_export_decl(&mut self, export_decl: &ExportDeclaration<'ast>) {
    match &export_decl.declaration {
      ast::Declaration::VariableDeclaration(var_decl) => {
        var_decl.declarations.iter().for_each(|decl| {
          decl.id.get_binding_identifiers().into_iter().for_each(|id| {
            self.add_local_export(&id.name, id.symbol_id(), id.span);
          });
          if let BindingPattern::BindingIdentifier(ref binding) = decl.id {
            let symbol_id = binding.symbol_id();
            if let Some(value) = self.extract_constant_value_from_expr(decl.init.as_ref()) {
              self.add_constant_symbol(symbol_id, ConstExportMeta::new(value, false));
            }
            let (is_side_effect_free_function, is_pure_annotation_only) = decl
              .init
              .as_ref()
              .map(|expr| match indirect_value(expr) {
                Expression::FunctionExpression(func) => {
                  let empty = func.is_side_effect_free();
                  (empty || func.pure, func.pure && !empty)
                }
                Expression::ArrowFunctionExpression(func) => {
                  let empty = func.is_side_effect_free();
                  (empty || func.pure, func.pure && !empty)
                }
                _ => (false, false),
              })
              .unwrap_or((false, false));
            if is_side_effect_free_function {
              self.mark_side_effect_free_function(
                symbol_id,
                is_pure_annotation_only,
                SymbolRefFlags::empty(),
              );
            }
          }
        });
      }
      ast::Declaration::FunctionDeclaration(fn_decl) => {
        let binding_id = fn_decl.id.as_ref().unwrap();
        let symbol_id = binding_id.symbol_id();
        self.add_local_export(binding_id.name.as_str(), symbol_id, binding_id.span);
        let empty = fn_decl.is_side_effect_free();
        let returns_parameter = !fn_decl.pure && returns_parameter(fn_decl);
        if empty || fn_decl.pure || returns_parameter {
          let mut flags = SymbolRefFlags::empty();
          flags.set(SymbolRefFlags::ReturnsParameter, returns_parameter);
          self.mark_side_effect_free_function(symbol_id, fn_decl.pure && !empty, flags);
        }
      }
      ast::Declaration::ClassDeclaration(cls_decl) => {
        let id = cls_decl.id.as_ref().unwrap();
        self.add_local_export(id.name.as_str(), id.symbol_id(), id.span);
      }
      _ => {}
    }
  }

  // If the reference is a global variable, `None` will be returned.
  fn resolve_symbol_from_reference(&self, id_ref: &IdentifierReference) -> Option<SymbolId> {
    let ref_id = id_ref.reference_id.get().unwrap_or_else(|| {
      panic!(
        "Identifier `{}` at {}..{} must have a reference id",
        id_ref.name, id_ref.span.start, id_ref.span.end
      )
    });
    self.result.symbol_ref_db.ast_scopes.symbol_id_for(ref_id)
  }

  fn scan_export_default_decl(&mut self, decl: &ExportDefaultDeclaration) {
    let local_binding_for_default_export = match &decl.declaration {
      ast::ExportDefaultDeclarationKind::Identifier(id) => {
        if let Some(symbol_id) = self.resolve_symbol_from_reference(id) {
          let scoping = self.result.symbol_ref_db.ast_scopes.scoping();
          let symbol_id_span = scoping.symbol_span(symbol_id);

          // We can only reuse the symbol if all the following conditions are met:
          // 1. Declaration is before `export default` (not: `export default foo; const foo = 1;`)
          // 2. Symbol is not an imported binding (not: `import { foo } from './other'; export default foo;`)
          // 3. Symbol has no redeclarations (not: `var foo = 1; var foo = 2; export default foo;`)
          // 4. Symbol has no write references (not: `let foo = 1; foo = 2; export default foo;`)
          // See https://github.com/rollup/rollup/blob/061a0387/test/function/samples/default-export-before-declaration
          let cannot_reuse_symbol = (id.span.is_unspanned()
            || symbol_id_span.is_unspanned()
            || symbol_id_span.start > id.span.start)
            || scoping.symbol_flags(symbol_id).is_import()
            || !scoping.symbol_redeclarations(symbol_id).is_empty()
            || scoping.get_resolved_references(symbol_id).any(Reference::is_write);
          if !cannot_reuse_symbol {
            self.result.default_export_ref.symbol = symbol_id;
            self.mark_exported_side_effect_free_function(symbol_id);
          }
        }
        None
      }
      ast::ExportDefaultDeclarationKind::FunctionDeclaration(fn_decl) => {
        let empty = fn_decl.is_side_effect_free();
        if empty || fn_decl.pure {
          self.result.ecma_view_meta.insert(EcmaViewMeta::TopExportedSideEffectsFreeFunction);
          let flags = self
            .result
            .symbol_ref_db
            .flags
            .entry(self.result.default_export_ref.symbol)
            .or_default();
          flags.insert(SymbolRefFlags::SideEffectsFreeFunction);
          if fn_decl.pure && !empty {
            flags.insert(SymbolRefFlags::PureAnnotationOnly);
          }
        }
        fn_decl.id.as_ref().map(|id| {
          let symbol_id = id.symbol_id();
          self.result.default_export_ref.symbol = symbol_id;
          (symbol_id, id.span)
        })
      }
      ast::ExportDefaultDeclarationKind::ClassDeclaration(cls_decl) => {
        cls_decl.id.as_ref().map(|id| {
          let symbol_id = id.symbol_id();
          self.result.default_export_ref.symbol = symbol_id;
          (symbol_id, id.span)
        })
      }
      _ => None,
    };
    let (reference, span) = local_binding_for_default_export
      .unwrap_or((self.result.default_export_ref.symbol, Span::default()));

    if let Some(v) = self.extract_constant_value_from_expr(decl.declaration.as_expression()) {
      self.add_constant_symbol(reference, ConstExportMeta::new(v, false));
    }

    self.declare_normal_symbol_ref(reference);
    self.add_local_export("default", reference, span);
  }

  fn scan_import_decl(&mut self, decl: &ImportDeclaration) {
    let mut meta = if decl.source.span().is_empty() {
      ImportRecordMeta::IsUnspannedImport
    } else {
      ImportRecordMeta::empty()
    };
    // The pre-processor keeps the phase only when `experimental.importDefer` is on.
    meta.set(ImportRecordMeta::DeferPhase, matches!(decl.phase, Some(ast::ImportPhase::Defer)));
    // `import source x from 'mod'` binds the source of `mod`, which is the default export of
    // the module that holds that source. See internal-docs/source-phase-imports/implementation.md.
    meta.set(ImportRecordMeta::SourcePhase, matches!(decl.phase, Some(ast::ImportPhase::Source)));
    let rec_id = self.add_import_record(
      &to_usv_str(decl.source.value),
      ImportKind::Import,
      decl.source.span(),
      decl.span,
      meta,
      None,
    );

    if let Some(ref with_clause) = decl.with_clause {
      self.add_with_clause(rec_id, with_clause);
    }
    self.result.imports.insert(decl.node_id(), rec_id);

    let Some(specifiers) = &decl.specifiers else { return };
    specifiers.iter().for_each(|spec| match spec {
      ast::ImportDeclarationSpecifier::ImportSpecifier(spec) => {
        let sym = spec.local.symbol_id();
        let imported = spec.imported.name();
        self.add_named_import(sym, imported.as_str(), rec_id, spec.imported.span());
      }
      ast::ImportDeclarationSpecifier::ImportDefaultSpecifier(spec) => {
        self.add_named_import(spec.local.symbol_id(), "default", rec_id, spec.span);
      }
      ast::ImportDeclarationSpecifier::ImportNamespaceSpecifier(spec) => {
        let symbol_id = spec.local.symbol_id();
        self.add_star_import(symbol_id, rec_id, spec.local.span());
      }
    });
  }

  fn scan_module_decl(&mut self, decl: &ModuleDeclaration<'ast>) {
    match decl {
      ast::ModuleDeclaration::ImportDeclaration(decl) => {
        self.esm_import_keyword.get_or_insert(Span::new(decl.span.start, decl.span.start + 6));
        self.scan_import_decl(decl);
      }
      ast::ModuleDeclaration::ExportAllDeclaration(decl) => {
        self.set_esm_export_keyword(Span::new(decl.span.start, decl.span.start + 6));
        self.scan_export_all_decl(decl);
      }
      ast::ModuleDeclaration::ExportNamedDeclaration(decl) => {
        self.set_esm_export_keyword(Span::new(decl.span.start, decl.span.start + 6));
        self.scan_export_named_decl(decl);
      }
      ast::ModuleDeclaration::ExportDeclaration(decl) => {
        self.set_esm_export_keyword(Span::new(decl.span.start, decl.span.start + 6));
        self.scan_export_decl(decl);
      }
      ast::ModuleDeclaration::ExportFromDeclaration(decl) => {
        self.set_esm_export_keyword(Span::new(decl.span.start, decl.span.start + 6));
        self.scan_export_from_decl(decl);
      }
      ast::ModuleDeclaration::ExportDefaultDeclaration(decl) => {
        self.set_esm_export_keyword(Span::new(decl.span.start, decl.span.start + 6));
        self.scan_export_default_decl(decl);
      }
      _ => {}
    }
  }

  pub fn add_referenced_symbol(&mut self, sym_ref: SymbolRef) {
    self.current_stmt_info.referenced_symbols.push(sym_ref.into());
  }

  #[inline]
  pub fn add_member_expr_reference(&mut self, member_expr_ref: MemberExprRef) {
    self.current_stmt_info.referenced_symbols.push(member_expr_ref.into());
  }

  /// Check if this identifier reference is the object of a member expression in a write context
  /// (e.g., `A` in `A.foo = 1`, `A.foo += 1`, `A.foo++`, `delete A.foo`).
  fn is_member_write_target(&self, ident_ref: &IdentifierReference) -> bool {
    ident_ref.reference_id.get().is_some_and(|ref_id| {
      self.result.symbol_ref_db.scoping().get_reference(ref_id).flags().is_member_write_target()
    })
  }

  /// Where the code inside `kind`, a function or class that no other function or class encloses,
  /// runs. `kind` is the last entry of `visit_path`.
  fn outermost_runs_at(&self, kind: AstKind<'ast>) -> RunsAt {
    let statement_start = RunsAt::Position(self.current_stmt_start);
    match kind {
      AstKind::Function(function) if function.is_declaration() => match &function.id {
        Some(id) if self.is_root_symbol(id.symbol_id()) => RunsAt::Body(id.symbol_id()),
        _ => statement_start,
      },
      AstKind::Function(_) | AstKind::ArrowFunctionExpression(_) => {
        match self.visit_path.iter().rev().nth(1) {
          // `const f = () => {}`: the body runs when `f` is called.
          Some(AstKind::VariableDeclarator(declarator)) => match &declarator.id {
            BindingPattern::BindingIdentifier(id) if self.is_root_symbol(id.symbol_id()) => {
              RunsAt::Body(id.symbol_id())
            }
            _ => statement_start,
          },
          _ => statement_start,
        }
      }
      _ => statement_start,
    }
  }

  fn is_root_symbol(&self, symbol_id: SymbolId) -> bool {
    self.result.symbol_ref_db.scoping().root_scope_id()
      == self.result.symbol_ref_db.symbol_scope_id(symbol_id)
  }

  fn try_diagnostic_forbid_const_assign(&mut self, id_ref: &IdentifierReference) -> Option<()> {
    let ref_id = id_ref.reference_id.get()?;
    let reference = &self.result.symbol_ref_db.scoping().get_reference(ref_id);
    if reference.is_write() {
      let symbol_id = reference.symbol_id()?;
      if self.result.symbol_ref_db.scoping().symbol_flags(symbol_id).is_const_variable() {
        self.result.errors.push(BuildDiagnostic::forbid_const_assign(
          self.immutable_ctx.id.to_string(),
          self.immutable_ctx.source.clone(),
          self.result.symbol_ref_db.symbol_name(symbol_id).into(),
          self.result.symbol_ref_db.scoping().symbol_span(symbol_id),
          id_ref.span(),
        ));
      }
    }
    None
  }

  /// return a `Some(SymbolRef)` if the identifier referenced a top level `IdentBinding`
  fn resolve_identifier_reference(&self, ident: &IdentifierReference) -> IdentifierReferenceKind {
    match self.resolve_symbol_from_reference(ident) {
      Some(symbol_id) => {
        if self.is_root_symbol(symbol_id) {
          IdentifierReferenceKind::Root((self.immutable_ctx.idx, symbol_id).into())
        } else {
          IdentifierReferenceKind::Other
        }
      }
      None => IdentifierReferenceKind::Global,
    }
  }

  /// StaticMemberExpression or ComputeMemberExpression with static key
  pub fn try_extract_parent_static_member_expr_chain(
    &self,
    max_len: usize,
  ) -> Option<(NodeId, Span, Vec<MemberExprProp>)> {
    let mut node_id = NodeId::DUMMY;
    let mut span = SPAN;
    let mut props = vec![];
    for ancestor_ast in self.visit_path.iter().rev().take(max_len) {
      match ancestor_ast {
        AstKind::StaticMemberExpression(expr) => {
          node_id = ancestor_ast.node_id();
          span = ancestor_ast.span();
          props.push(MemberExprProp {
            name: expr.property.name.as_str().into(),
            span: expr.property.span(),
            optional: expr.optional,
          });
        }
        AstKind::ComputedMemberExpression(expr) => {
          if let Some(name) = expr.static_property_name().and_then(JSStr::as_str) {
            node_id = ancestor_ast.node_id();
            span = ancestor_ast.span();
            props.push(MemberExprProp {
              name: name.into(),
              span: expr.expression.span(),
              optional: expr.optional,
            });
          } else {
            break;
          }
        }
        _ => break,
      }
    }
    (!props.is_empty()).then_some((node_id, span, props))
  }

  /// Returns the `BinaryExpression` node, its span and `key` if the visited identifier is `ns` in
  /// `'key' in ns`.
  pub fn try_extract_parent_in_operator_key(&self) -> Option<(NodeId, Span, CompactStr)> {
    let AstKind::BinaryExpression(expr) = self.visit_path.last()? else {
      return None;
    };
    if expr.operator != ast::BinaryOperator::In {
      return None;
    }
    let Expression::StringLiteral(key) = &expr.left else {
      return None;
    };
    Some((expr.node_id(), expr.span, key.value.as_str()?.into()))
  }

  // `console` in `console.log` is a global reference
  pub fn is_global_identifier_reference(&self, ident: &IdentifierReference) -> bool {
    let symbol_id = self.resolve_symbol_from_reference(ident);
    symbol_id.is_none()
  }

  /// If it is not a top level `this` reference visit position
  pub fn is_this_nested(&self) -> bool {
    self.is_nested_this_inside_class
      || self
        .scope_stack
        .iter()
        .any(|flags| flags.contains(ScopeFlags::Function) && !flags.contains(ScopeFlags::Arrow))
  }

  /// Whether the member expression at `visit_path[member_idx]` is the callee of a call or the tag
  /// of a tagged template. Such a call passes the object of the member expression as `this`.
  fn member_is_called(&self, member_idx: usize) -> bool {
    self.is_callee_at(member_idx, self.visit_path[member_idx].node_id())
  }

  pub fn in_side_try_catch_block(&self) -> bool {
    for kind in self.visit_path.iter().rev() {
      match kind {
        AstKind::TryStatement(_) => return true,
        AstKind::ArrowFunctionExpression(_) | AstKind::FunctionBody(_) | AstKind::Function(_) => {
          return false;
        }
        _ => {}
      }
    }
    false
  }

  #[inline]
  pub fn create_constant_eval_ctx(&'me self) -> ConstEvalCtx<'me, 'ast> {
    ConstEvalCtx {
      ast: oxc::ast::builder::AstBuilder::new(self.immutable_ctx.allocator),
      scope: self.result.symbol_ref_db.scoping(),
      constant_map: &self.result.constant_export_map,
      overrode_get_constant_value_from_reference_id: None,
    }
  }

  pub fn extract_constant_value_from_expr(
    &self,
    expr: Option<&Expression<'ast>>,
  ) -> Option<ConstantValue> {
    if !self.immutable_ctx.flat_options.inline_const_enabled() {
      return None;
    }
    expr.and_then(|expr| try_extract_const_literal(&self.create_constant_eval_ctx(), expr))
  }

  /// See internal-docs/inline-const/design.md.
  pub fn add_constant_symbol(&mut self, symbol_id: SymbolId, value: ConstExportMeta) {
    let scoping = self.result.symbol_ref_db.scoping();
    let is_facade = self.result.symbol_ref_db.is_facade_symbol(symbol_id);
    // A repeated `var` declaration assigns without a write reference.
    let is_redeclared = !is_facade && !scoping.symbol_redeclarations(symbol_id).is_empty();
    if is_redeclared || eval_can_assign(scoping, symbol_id) {
      return;
    }
    if !is_facade && scoping.symbol_is_mutated(symbol_id) {
      // The writes can all be in functions that no code calls. See
      // `collect_deferred_write_constants`.
      if !value.commonjs_export {
        self.mutated_constant_candidates.push((symbol_id, value));
      }
      return;
    }
    self.result.constant_export_map.insert(symbol_id, value);
  }

  /// Records a write to a binding in `mutated_root_lets` for `collect_deferred_write_constants`.
  pub fn record_root_write(&mut self, ident_ref: &IdentifierReference) {
    if self.mutated_root_lets.is_empty() {
      return;
    }
    let Some(reference_id) = ident_ref.reference_id.get() else {
      return;
    };
    let reference = self.result.symbol_ref_db.scoping().get_reference(reference_id);
    if reference.is_write()
      && let Some(symbol_id) = reference.symbol_id()
      && self.mutated_root_lets.contains(&symbol_id)
    {
      self.root_writes.push((symbol_id, self.current_stmt_idx, self.is_top_level));
    }
  }

  /// Keeps the rejected literal bindings that the link stage can still make constants: an exported
  /// `let` whose every write is inside a function. The link stage checks that no code can call
  /// those functions. See internal-docs/constant-branches/implementation.md.
  ///
  /// Only `let`: a read before the module runs (in an import cycle) throws for a `let`, which is
  /// the case that inlining a never-written `let` already accepts. The same read of a `var` gives
  /// `undefined`.
  fn collect_deferred_write_constants(&mut self) {
    if self.mutated_constant_candidates.is_empty() {
      return;
    }
    let candidates = std::mem::take(&mut self.mutated_constant_candidates);
    let exported_symbols = self
      .result
      .named_exports
      .values()
      .filter(|local_export| !local_export.came_from_commonjs)
      .map(|local_export| local_export.referenced.symbol)
      .collect::<FxHashSet<_>>();
    let mut writes_by_symbol = candidates
      .iter()
      .filter(|(symbol_id, _)| {
        self.mutated_root_lets.contains(symbol_id) && exported_symbols.contains(symbol_id)
      })
      .map(|(symbol_id, _)| (*symbol_id, Some(Vec::new())))
      .collect::<FxHashMap<SymbolId, Option<Vec<StmtInfoIdx>>>>();
    if writes_by_symbol.is_empty() {
      return;
    }
    for (symbol_id, stmt_idx, runs_at_module_evaluation) in &self.root_writes {
      if let Some(writer_stmts) = writes_by_symbol.get_mut(symbol_id) {
        if *runs_at_module_evaluation {
          *writer_stmts = None;
        } else if let Some(writer_stmts) = writer_stmts {
          writer_stmts.push(*stmt_idx);
        }
      }
    }
    for (symbol_id, meta) in candidates {
      let Some(Some(mut writer_stmts)) = writes_by_symbol.remove(&symbol_id) else {
        continue;
      };
      // Each write must be one that the visitor recorded. Otherwise a write is not known.
      let write_count = self
        .result
        .symbol_ref_db
        .get_resolved_references(symbol_id)
        .filter(|reference| reference.is_write())
        .count();
      let symbol_ref: SymbolRef = (self.immutable_ctx.idx, symbol_id).into();
      let declared_stmts = self.result.stmt_infos.declared_stmts_by_symbol(&symbol_ref);
      if write_count != writer_stmts.len()
        || writer_stmts.iter().any(|stmt_idx| declared_stmts.contains(stmt_idx))
      {
        continue;
      }
      writer_stmts.sort_unstable();
      writer_stmts.dedup();
      self.result.deferred_write_constants.push(DeferredWriteConstant {
        symbol: symbol_id,
        meta,
        writer_stmts,
      });
    }
  }

  fn is_import_expr_ignored_by_comment(&mut self, expr: &ImportExpression<'ast>) -> bool {
    let mut should_ignore = false;
    while self.current_comment_idx < self.immutable_ctx.comments.len() {
      let comment = &self.immutable_ctx.comments[self.current_comment_idx];
      if comment.attached_to >= expr.span.end {
        break;
      }
      if comment.attached_to >= expr.span.start && comment.is_vite() {
        should_ignore = true;
      }
      self.current_comment_idx += 1;
    }
    should_ignore
  }
}

#[derive(Debug, Clone, Copy)]
pub enum IdentifierReferenceKind {
  /// global variable
  Global,
  /// top level variable
  Root(SymbolRef),
  /// rest
  Other,
}

/// Returns `Some(is_pure_annotation_only)` when a function is side-effect free, either because its
/// body is empty or because it carries `@__NO_SIDE_EFFECTS__`.
fn side_effect_free_function_kind(empty: bool, pure: bool) -> Option<bool> {
  (empty || pure).then_some(pure && !empty)
}

/// Returns `fn` for `(0, fn)`.
///
/// DCE folds `true ? fn : x` to `(0, fn)` so that `fn` stays unnamed (oxc-project/oxc#30052). It is
/// still the same function, but a check for a bare function misses it, and unused calls to it stay.
/// oxc-project/oxc#30602 fixes the same gap inside oxc. It does not replace this check.
fn indirect_value<'a, 'ast>(expr: &'a Expression<'ast>) -> &'a Expression<'ast> {
  match expr {
    Expression::SequenceExpression(seq)
      if seq.expressions.len() == 2 && seq.expressions[0].is_number_0() =>
    {
      &seq.expressions[1]
    }
    _ => expr,
  }
}

fn returns_parameter(func: &ast::Function) -> bool {
  if func.r#async || func.generator {
    return false;
  }
  let Some(body) = &func.body else { return false };
  let [ast::Statement::ReturnStatement(ret)] = body.statements.as_slice() else { return false };
  let Some(Expression::Identifier(ident)) =
    ret.argument.as_ref().map(Expression::get_inner_expression)
  else {
    return false;
  };
  func.params.is_side_effect_free()
    && func.params.items.iter().any(|param| {
      matches!(&param.pattern, BindingPattern::BindingIdentifier(binding) if binding.name == ident.name)
    })
}
