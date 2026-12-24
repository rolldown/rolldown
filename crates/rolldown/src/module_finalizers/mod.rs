use bitflags::bitflags;
use oxc::allocator::GetAllocator;
use oxc::ast::ast::{BindingIdentifier, CallExpression, IdentifierName, ObjectPropertyKind};
use oxc::ast::builder::{AstBuilder, DummyAstBuilder, GetAstBuilder};
use oxc::semantic::{NodeId, ReferenceId, ScopeFlags, SymbolId};
use oxc::{
  allocator::{self, Allocator, CloneIn, Dummy, IntoIn, ReplaceWith, TakeIn},
  ast::ast::{
    self, ClassElement, Expression, IdentifierReference, ImportExpression, Statement,
    VariableDeclarationKind,
  },
  span::{GetSpan, GetSpanMut, SPAN, Span},
  transformer::ESFeature,
};
use rolldown_common::{
  AstScopes, Chunk, ChunkIdx, ChunkKind, ConcatenateWrappedModuleKind, ConcatenatedGroupEvent,
  EcmaModuleAstUsage, ExportsKind, ImportAttributes, ImportKind, ImportRecordIdx, ImportRecordMeta,
  InlineConstMode, MemberExprProp, MemberExprRefResolution, Module, ModuleIdx,
  ModuleNamespaceIncludedReason, ModuleType, NamespaceAlias, NormalModule, OutputExports,
  OutputFormat, Platform, RenderedConcatenatedModuleParts, Specifier, StmtInfoIdx, SymbolRef,
  SymbolRefFlags, WrapKind, is_lazy_proxy,
};
use rolldown_ecmascript::{EcmaAst, ToSourceString};
use rolldown_ecmascript_utils::{
  BindingIdentifierFactoryExt as _, BindingPatternExt, CallExpressionExt,
  CallExpressionFactoryExt as _, ClassElementFactoryExt as _, ExpressionExt,
  ExpressionFactoryExt as _, StatementExt, StatementFactoryExt as _, parse_injected_expression,
};
use rolldown_error::{EmptyImportMetaKind, EventKindSwitcher};

use crate::hmr::utils::create_request_lazy_call;
use std::borrow::Cow;

mod finalizer_context;
mod impl_visit_mut;
use finalizer_context::ModuleWrapperMode;
pub use finalizer_context::ScopeHoistingFinalizerContext;
use oxc_str::{CompactStr, Ident};
use rolldown_std_utils::absolutize_path_buf;
use rolldown_utils::ecmascript::is_validate_identifier_name;
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rolldown_utils::url::clean_url;
use rustc_hash::{FxHashMap, FxHashSet};
use sugar_path::SugarPath;

use crate::esm_init_obligations::{
  ObligationPurpose, WrappedEsmInitTarget, WrappedEsmInitTargetContext,
  collect_entry_reexported_wrapper_inits, collect_wrapped_esm_init_targets_for_import_record,
  record_is_init_obligation,
};
use crate::stages::generate_stage::{
  InlineReader,
  order_wrap_state::{OrderCjsCarrierKey, OrderWrapState},
};
use crate::types::linking_metadata::LinkingMetadata;
use crate::utils;
use crate::utils::external_import_interop::import_record_needs_interop;

mod hmr;
mod rename;
mod source_phase;

#[derive(Clone, Copy)]
enum DeferredRequest {
  Static,
  Dynamic,
}

bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct TraverseState: u8 {
        const TopLevel = 1;
        /// - `if (test) {} else {}`
        /// - test ? a : b
        /// - test1 || test2
        /// - test1 && test2
        /// - test1 ?? test2
        const SmartInlineConst = 1 << 1;
        const IsRootLevel = 1 << 2;
    }
}

bitflags! {
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub struct FinalizedExprProcessHint: u8 {
      const FromCjsWrapKindEntry = 1;
  }
}

/// Represents different ways to identify a name for `keep_names` functionality.
#[derive(Clone, Debug, Copy)]
pub enum KeepNameId<'a> {
  /// A symbol ID from the AST's symbol table.
  SymbolId(SymbolId),
  /// A reference ID from the AST's reference table.
  ReferenceId(ReferenceId),
  /// A string name used directly (e.g., for "default" exports).
  CompactStr(&'a CompactStr),
}

/// Detaches the finalized import statement from its module's arena and source space, so it can
/// be prepended to the recipient module's AST after every finalizer has run.
/// See internal-docs/ast-mutation/implementation.md ("Transferred Finalized Imports").
fn transferred_import_ast(stmt: &Statement<'_>) -> EcmaAst {
  use oxc::ast_visit::VisitJsMut as _;

  // Each fragment holds one initializer; avoid reserving the default 16 KiB chunk for it.
  let allocator = Allocator::with_capacity(512);
  // SAFETY: The statement is cloned into the allocator used for the program.
  unsafe {
    EcmaAst::from_allocator_and_source(arcstr::ArcStr::new(), allocator, |allocator| {
      // Plain `clone_in` clears semantic IDs; the recipient must never query the donor's side
      // tables with them.
      let mut stmt = stmt.clone_in(allocator);
      // Reset every span so donor offsets are never attributed to the recipient's source.
      SpanRewriter(SPAN).visit_statement(&mut stmt);
      ast::Program::new(
        SPAN,
        oxc::span::SourceType::mjs(),
        "",
        [],
        None,
        [],
        [stmt],
        &DummyAstBuilder::new(allocator),
      )
    })
  }
}

/// Finalizer for emitting output code with scope hoisting.
pub struct ScopeHoistingFinalizer<'me, 'ast: 'me> {
  pub ctx: ScopeHoistingFinalizerContext<'me>,
  pub scope: &'me AstScopes,
  pub ast_builder: AstBuilder<'ast>,
  comment_moves: Option<FxHashMap<NodeId, NodeId>>,
  /// Wrapped-ESM importees whose `init_*()` call was already emitted while finalizing this
  /// module, so the various init-emission paths don't emit duplicates.
  pub generated_init_esm_importee_ids: FxHashSet<ModuleIdx>,
  /// Last static request included in an earlier deferred preparation in this module.
  prepared_through: Option<ImportRecordIdx>,
  pub generated_order_cjs_carriers: FxHashSet<OrderCjsCarrierKey>,
  /// Dependency initializer calls for the module's `__esmAsync` wrapper.
  pub async_dep_inits: Option<allocator::Vec<'ast, Expression<'ast>>>,
  pub scope_stack: Vec<ScopeFlags>,
  pub state: TraverseState,
  pub top_level_var_bindings: FxIndexSet<Ident<'ast>>,
  pub cur_stmt_index: usize,
  /// `(insert position, original name, new name, only_default)`. See
  /// `class_body_has_unknown_static_key` for `only_default`.
  pub keep_name_statement_to_insert: Vec<(usize, CompactStr, CompactStr, bool)>,
  pub hoisted_keep_names: Vec<(CompactStr, CompactStr)>,
  pub needs_hosted_top_level_binding: bool,
  pub module_namespace_included: bool,
  /// Finalized init statements this module donates to another module of its chunk
  /// (`Chunk::remove_map`), as detached fragments. See `transfer_import_stmt`.
  pub transferred_import_record: Vec<(ImportRecordIdx, EcmaAst)>,
  pub rendered_concatenated_wrapped_module_parts: RenderedConcatenatedModuleParts,
  /// For a root or a member of a deferred group: the index of each `Init` event in
  /// `group_events`, and the index of its statement in the body (`move_group_init_stmts`).
  pub group_init_stmts: Vec<(usize, usize)>,
  /// The `Init` event of the statement that `transform_or_remove_import_export_stmt` made last.
  /// `remove_unused_top_level_stmt` adds it to `group_init_stmts` when it pushes the statement.
  pub pending_group_init: Option<usize>,
  pub rendered_external_imports: Vec<ModuleIdx>,
  pub json_module_inlined_prop: Option<Box<FxHashMap<SymbolId, ast::Expression<'ast>>>>,
  /// Reference ids of `import.meta.ROLLDOWN_FILE_URL_*` accesses that no emitted file matches.
  ///
  /// Deduplicated by reference id, because `try_rewrite_member_expr` runs *twice* on every member
  /// expression it fails to rewrite: `visit_expression` calls it, and on `None` the arm falls
  /// through to `walk_expression`, which re-dispatches the very same node into
  /// `visit_member_expression`, where the identical lookup is attempted again. Pushing
  /// `BuildDiagnostic`s straight into a `Vec` here would report each unknown reference id twice.
  ///
  /// Deduplicating also makes a reference id that is accessed several times report once, matching
  /// Rollup, which throws on the first access it renders.
  pub missing_file_reference_ids: FxIndexMap<CompactStr, Span>,
  /// Code returned by `resolveFileUrl` that failed to parse, as `(plugin name, message)`.
  /// Collected here because the finalizer is sync and rayon-parallel; `finalize_modules`
  /// turns these into plugin-attributed build errors once the parallel pass is done.
  pub resolve_file_url_errors: Vec<(Cow<'static, str>, String)>,
  /// Spans of the `import.meta` accesses this finalizer could not rewrite away, and so replaced
  /// with an empty object.
  ///
  /// Keyed by span, because an `import.meta.<prop>` that fails to rewrite is reached twice: once
  /// as the member expression (which knows the property) and once as the bare `import.meta`
  /// object it walks into. The first insert wins, so the property-aware one is kept.
  pub surviving_import_meta_spans: FxIndexMap<Span, EmptyImportMetaKind>,
  /// Spans of JSX element names that would be rewritten to a computed member expression, which a
  /// JSX element name can't hold: an import whose name is not a valid identifier, read as a
  /// bracketed property.
  pub unsupported_jsx_element_names: Vec<Span>,
  /// Import records of externals whose attributes the output drops, with the span of the `with`
  /// clause.
  pub dropped_import_attributes: Vec<(ImportRecordIdx, Span)>,
  /// Spans of the `import.defer()` calls of an external module that CommonJS output lowers to
  /// `import()`. The flag is `true` when the call has a second argument, and `false` when
  /// `output.dynamicImportInCjs` keeps the native `import()`.
  pub lowered_external_dynamic_defer_imports: Vec<(Span, bool)>,
  /// Member target currently lowered by an enclosing assignment/update, skipped in
  /// `visit_simple_assignment_target`.
  pub skip_deferred_write_target: Option<NodeId>,
}

impl<'me, 'ast> ScopeHoistingFinalizer<'me, 'ast> {
  pub fn is_global_identifier_reference(&self, id_ref: &IdentifierReference) -> bool {
    let Some(reference_id) = id_ref.reference_id.get() else {
      // Some `IdentifierReference`s constructed by bundler don't have a `ReferenceId`. They might be global variables.
      // But we don't care about them in this method. This method is only used to check if a `IdentifierReference` from user code is a global variable.
      return false;
    };
    self.scope.is_unresolved(reference_id)
  }

  pub fn canonical_name_for(&self, symbol: SymbolRef) -> &'me str {
    self.assert_record_symbol_is_bridged(symbol);
    self.ctx.symbol_db.canonical_name_for_or_original(symbol, &self.ctx.chunk.canonical_names)
  }

  /// A symbol an inline common chunk record owns is read from any other chunk through a bridge
  /// (`finalized_expr_for_symbol_ref`). A carrier's name table holds the record's names too, so
  /// printing one of them bare in the carrier's own code would name a binding that exists only
  /// inside the factory, or a same-named binding of the carrier. A missed path fails the build
  /// instead of printing that name.
  fn assert_record_symbol_is_bridged(&self, symbol: SymbolRef) {
    if !self.ctx.inline_state.has_records() {
      return;
    }
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(symbol);
    let Some(owner_chunk) = self.ctx.symbol_db.get(canonical_ref).chunk_idx else {
      return;
    };
    assert!(
      owner_chunk == self.ctx.chunk_idx || !self.ctx.inline_state.is_record(owner_chunk),
      "symbol `{}` of inline common chunk record {:?} is printed by name in chunk {:?}; a record's symbols are read through bridges",
      canonical_ref.name(self.ctx.symbol_db),
      owner_chunk,
      self.ctx.chunk_idx
    );
  }

  pub fn canonical_name_for_runtime(&self, name: &str) -> &'me str {
    let sym_ref = self.ctx.runtime.resolve_symbol(name);
    self.canonical_name_for(sym_ref)
  }

  pub fn canonical_ref_for_runtime(&self, name: &str) -> SymbolRef {
    self.ctx.runtime.resolve_symbol(name)
  }

  pub fn finalized_expr_for_runtime_symbol(&self, name: &str) -> ast::Expression<'ast> {
    let (expr, _) =
      self.finalized_expr_for_symbol_ref(self.ctx.runtime.resolve_symbol(name), false, false);
    expr
  }

  fn finalized_require_expr(&self) -> ast::Expression<'ast> {
    let require = self.finalized_expr_for_runtime_symbol("__require");
    let Some((_, module)) = &self.ctx.chunk.node_require_factory else {
      return require;
    };
    let module = module.get_or_init(|| {
      self.ctx.modules[self.ctx.runtime.id()]
        .as_normal()
        .expect("runtime must be a normal module")
        .import_records
        .iter()
        .filter(|record| record.module_request.as_str() == "node:module")
        .map(|record| record.state.into_resolved_module())
        .find(|&module| self.ctx.modules[module].is_external())
    });
    if module.is_some() {
      ast::Expression::new_call_expression_with_pure(SPAN, require, None, [], false, true, self)
    } else {
      require
    }
  }

  /// Whether this module is the root or a member of a deferred group.
  fn is_in_deferred_group(&self) -> bool {
    !matches!(
      self.ctx.linking_info.concatenated_wrapped_module_kind,
      ConcatenateWrappedModuleKind::None
    )
  }

  /// Whether `module_idx` is a member of a deferred group. A member has no `init_*` wrapper.
  fn is_deferred_group_member(&self, module_idx: ModuleIdx) -> bool {
    matches!(
      self.ctx.linking_infos[module_idx].concatenated_wrapped_module_kind,
      ConcatenateWrappedModuleKind::Inner
    )
  }

  /// Records that the body of this module evaluates `member`, a member of the same deferred
  /// group. The statement of the import has no init call.
  fn record_group_member(&mut self, member: ModuleIdx) {
    debug_assert!(
      self.is_in_deferred_group(),
      "{} imports a member of a deferred group, but is not in the group",
      self.ctx.module.stable_id
    );
    self
      .rendered_concatenated_wrapped_module_parts
      .group_events
      .push(ConcatenatedGroupEvent::Member(member));
  }

  /// Records `call`, a call of an init function of a module outside the group, in the body of a
  /// root or a member of a deferred group. The renderer can copy the call before a member body
  /// (a pre-call).
  fn record_group_call(&mut self, call: &ast::Expression<'ast>) {
    if !self.is_in_deferred_group() {
      return;
    }
    let text =
      ast::Statement::new_expression_statement(SPAN, call.clone_in(self.allocator()), self)
        .to_output_source_string(self.ctx.options.charset.is_ascii());
    self
      .rendered_concatenated_wrapped_module_parts
      .group_events
      .push(ConcatenatedGroupEvent::Call(CompactStr::new(text.trim_end())));
  }

  /// `record_group_call` for the init of `importee_idx`. A no-op init needs no pre-call.
  fn record_group_init_call(&mut self, importee_idx: ModuleIdx, call: &ast::Expression<'ast>) {
    if self.ctx.final_esm_init_metadata.init_is_noop(importee_idx)
      && self.ctx.linking_infos[importee_idx].import_defer_tracked_deps.is_none()
    {
      return;
    }
    self.record_group_call(call);
  }

  /// Records an `Init` event, with no text yet, in a root or a member of a deferred group. The
  /// statement of the event writes a binding or a namespace object at the place of an import or
  /// a re-export statement. Returns the index of the event.
  fn record_group_init(&mut self) -> Option<usize> {
    if !self.is_in_deferred_group() {
      return None;
    }
    let events = &mut self.rendered_concatenated_wrapped_module_parts.group_events;
    events.push(ConcatenatedGroupEvent::Init(CompactStr::new("")));
    Some(events.len() - 1)
  }

  /// A member body runs before the whole body of its importer (`append_group_member_bodies` in
  /// `render_esm`). A wrapper runs the statements of the imports in source order: the binding of
  /// an import is ready before the init call of each later import. Thus the statement of each
  /// `Init` event with a later `Member` event moves out of the body, and the event gets the text
  /// of the statement. Each other statement stays in the body, and its event goes away.
  /// See internal-docs/import-defer/implementation.md ("Deferred groups").
  fn move_group_init_stmts(
    &mut self,
    program: &mut ast::Program<'ast>,
    last_import_stmt_idx: &mut usize,
  ) {
    if self.group_init_stmts.is_empty() {
      return;
    }
    let group_init_stmts = std::mem::take(&mut self.group_init_stmts);
    let last_member = self
      .rendered_concatenated_wrapped_module_parts
      .group_events
      .iter()
      .rposition(|event| matches!(event, ConcatenatedGroupEvent::Member(_)));
    let (moved, kept): (Vec<_>, Vec<_>) = group_init_stmts
      .into_iter()
      .partition(|&(event_idx, _)| last_member.is_some_and(|last| event_idx < last));
    if !moved.is_empty() {
      let moved_by_body_idx = moved
        .iter()
        .map(|&(event_idx, body_idx)| (body_idx, event_idx))
        .collect::<FxHashMap<_, _>>();
      for (body_idx, stmt) in program.body.take_in(self).into_iter().enumerate() {
        let Some(&event_idx) = moved_by_body_idx.get(&body_idx) else {
          program.body.push(stmt);
          continue;
        };
        let text = self.group_init_text(stmt);
        self.rendered_concatenated_wrapped_module_parts.group_events[event_idx] =
          ConcatenatedGroupEvent::Init(text);
      }
      // The positions in the body that the caller recorded before the move: the end of the
      // imports, and the place of the `__name()` statement of `export default function () {}`.
      let mut moved_body_idxs = moved_by_body_idx.into_keys().collect::<Vec<_>>();
      moved_body_idxs.sort_unstable();
      let removed_before = |position: usize| moved_body_idxs.partition_point(|&idx| idx < position);
      *last_import_stmt_idx -= removed_before(*last_import_stmt_idx);
      for (position, ..) in &mut self.keep_name_statement_to_insert {
        *position -= removed_before(*position);
      }
    }
    if !kept.is_empty() {
      let kept_events = kept.into_iter().map(|(event_idx, _)| event_idx).collect::<FxHashSet<_>>();
      let mut event_idx = 0;
      self.rendered_concatenated_wrapped_module_parts.group_events.retain(|_| {
        let keep = !kept_events.contains(&event_idx);
        event_idx += 1;
        keep
      });
    }
  }

  /// The text of a statement that moves out of the body, in the form that the walk gives to the
  /// statements of a wrapped body: `var x = e` becomes `x = e`, and `x` goes into the hoisted
  /// `var` list of the module.
  fn group_init_text(&mut self, stmt: Statement<'ast>) -> CompactStr {
    let stmt = match stmt {
      Statement::VariableDeclaration(mut decl) => {
        let (expr, bindings) = self
          .var_declaration_to_expr_seq_and_bindings(&mut decl, TraverseState::TopLevel)
          .expect("the finalizer makes only top-level `var` declarations for imports");
        self.top_level_var_bindings.extend(bindings);
        Statement::new_expression_statement(SPAN, expr, self)
      }
      stmt => stmt,
    };
    CompactStr::new(stmt.to_output_source_string(self.ctx.options.charset.is_ascii()).trim_end())
  }

  /// Build the `init_x()` call expression for a wrapped (`WrapKind::Esm`) importee.
  ///
  /// - `mark_pure_if_noop`: annotate the call `/* @__PURE__ */` when the importee's init is a
  ///   no-op (empty wrapped-ESM closure), letting the default `dce-only` minify drop it.
  /// - `await_if_tla`: wrap the call in `await` when the importee is TLA-tainted.
  fn wrapped_esm_init_call_expr(
    &self,
    importee_idx: ModuleIdx,
    call_span: Span,
    mark_pure_if_noop: bool,
    await_if_tla: bool,
  ) -> ast::Expression<'ast> {
    let importee_linking_info = &self.ctx.linking_infos[importee_idx];
    let target = self
      .ctx
      .order_wrap_state
      .esm_init_target(importee_idx, importee_linking_info)
      .expect("wrapped ESM init call should have an init target");
    // `init_foo`
    let (wrapper_ref_expr, _) =
      self.finalized_expr_for_symbol_ref(target.wrapper_ref, false, false);
    // `init_foo()`. The call of a tracked module (`import defer`) changes its state record, so it
    // is never pure.
    let init_call = ast::Expression::new_call_expression_with_pure(
      call_span,
      wrapper_ref_expr,
      None,
      [],
      false,
      mark_pure_if_noop
        && self.ctx.final_esm_init_metadata.init_is_noop(importee_idx)
        && importee_linking_info.import_defer_tracked_deps.is_none(),
      self,
    );
    if await_if_tla && target.tla_tainted {
      // `await init_foo()`
      ast::Expression::new_await_expression(SPAN, init_call, self)
    } else {
      init_call
    }
  }

  /// `init_foo(init_bar)`: when the importer `bar` and the importee `foo` are both tracked
  /// (`import defer`), the eager import passes the init function of the importer. `__esmState`
  /// reads its record to follow the evaluation walk (spec `InnerModuleEvaluation`).
  /// Returns true when it passed the caller.
  fn pass_tracked_caller(
    &self,
    init_expr: &mut ast::Expression<'ast>,
    importee_idx: ModuleIdx,
  ) -> bool {
    if self.ctx.linking_infos[importee_idx].import_defer_tracked_deps.is_none() {
      return false;
    }
    let Some(caller_expr) = self.tracked_caller_expr() else { return false };
    let ast::Expression::CallExpression(call) = init_expr else { return false };
    call.arguments.push(caller_expr.into());
    true
  }

  /// `init_bar`, the init symbol of this module, when the module is tracked (`import defer`).
  fn tracked_caller_ref(&self) -> Option<SymbolRef> {
    self.ctx.linking_info.import_defer_tracked_deps.as_ref().and(self.ctx.linking_info.wrapper_ref)
  }

  /// `init_bar`, the init function of this module, when the module is tracked (`import defer`).
  fn tracked_caller_expr(&self) -> Option<ast::Expression<'ast>> {
    let caller_ref = self.tracked_caller_ref()?;
    Some(self.finalized_expr_for_symbol_ref(caller_ref, false, false).0)
  }

  /// Call expression for a wrapped ESM initializer or a shared deferred eager initializer,
  /// passing `caller_ref` when both sides are tracked (`import defer`) and guarding TLA with
  /// `__esmDepDone(...) || await ...`.
  pub(super) fn tracked_init_call_expr(
    &self,
    init_ref: SymbolRef,
    is_tracked: bool,
    tla_tainted: bool,
    caller_ref: Option<SymbolRef>,
    mark_pure: bool,
    span: Span,
  ) -> ast::Expression<'ast> {
    let make_call = |pure: bool| {
      let (callee, _) = self.finalized_expr_for_symbol_ref(init_ref, false, false);
      let mut call =
        ast::Expression::new_call_expression_with_pure(span, callee, None, [], false, pure, self);
      if is_tracked && let Some(caller_ref) = caller_ref {
        let (caller_expr, _) = self.finalized_expr_for_symbol_ref(caller_ref, false, false);
        if let ast::Expression::CallExpression(call_expr) = &mut call {
          call_expr.arguments.push(caller_expr.into());
        }
      }
      call
    };
    let init_call = make_call(mark_pure && !is_tracked);
    if !tla_tainted {
      return init_call;
    }
    let (true, Some(caller_ref)) = (is_tracked, caller_ref) else {
      return ast::Expression::new_await_expression(SPAN, init_call, self);
    };
    let (importee_init, _) = self.finalized_expr_for_symbol_ref(init_ref, false, false);
    let (caller_expr, _) = self.finalized_expr_for_symbol_ref(caller_ref, false, false);
    let dep_done = ast::Expression::new_call_expression(
      SPAN,
      self.finalized_expr_for_runtime_symbol("__esmDepDone"),
      None,
      [init_call.into(), importee_init.into(), caller_expr.into()],
      false,
      self,
    );
    let await_call = make_call(false);
    ast::Expression::new_logical_expression(
      SPAN,
      dep_done,
      ast::LogicalOperator::Or,
      ast::Expression::new_await_expression(SPAN, await_call, self),
      self,
    )
  }

  /// Call expression for a removed tracked barrel's shared eager initializer (`eager_*`).
  fn shared_deferred_eager_init_call_expr(
    &self,
    importee_idx: ModuleIdx,
    span: Span,
  ) -> ast::Expression<'ast> {
    let importee_meta = &self.ctx.linking_infos[importee_idx];
    let eager_init = importee_meta
      .shared_deferred_eager_init
      .as_ref()
      .expect("shared deferred eager init target should have metadata");
    self.tracked_init_call_expr(
      eager_init.symbol,
      true,
      importee_meta.is_tla_or_contains_tla_dependency,
      self.tracked_caller_ref(),
      false,
      span,
    )
  }

  /// The init call of an eager import in the body of this module `bar`: an import statement
  /// (`import './foo'`), an `export * from './foo'` statement, or a target of an excluded
  /// re-export. Each of these calls must use this form, because the state record of a tracked
  /// module follows the evaluation walk only when the importer passes its init function.
  /// - `init_foo()`, or `await init_foo()` when `foo` is TLA-tainted. The call is
  ///   `/* @__PURE__ */` when the init of `foo` is a no-op.
  /// - `init_foo(init_bar)` when `bar` and `foo` are both tracked (`import defer`).
  /// - `__esmDepDone(init_foo(init_bar), init_foo, init_bar) || await init_foo(init_bar)` when
  ///   they are both tracked and `foo` is TLA-tainted. The import waits only when `foo` did not
  ///   finish, so that the body of `bar` runs synchronously after a deferred import prepared it.
  fn import_stmt_init_expr(&self, importee_idx: ModuleIdx, span: Span) -> ast::Expression<'ast> {
    let mut init_call = self.wrapped_esm_init_call_expr(importee_idx, span, true, false);
    let tracked = self.pass_tracked_caller(&mut init_call, importee_idx);
    let tla_tainted = self
      .ctx
      .order_wrap_state
      .esm_init_target(importee_idx, &self.ctx.linking_infos[importee_idx])
      .is_some_and(|target| target.tla_tainted);
    if !tla_tainted {
      return init_call;
    }
    let (true, Some(caller_expr)) = (tracked, self.tracked_caller_expr()) else {
      return ast::Expression::new_await_expression(SPAN, init_call, self);
    };
    let importee_init = self
      .finalized_expr_for_symbol_ref(
        self.ctx.linking_infos[importee_idx].wrapper_ref.expect("a tracked module is wrapped"),
        false,
        false,
      )
      .0;
    let dep_done = ast::Expression::new_call_expression(
      SPAN,
      self.finalized_expr_for_runtime_symbol("__esmDepDone"),
      None,
      [init_call.into(), importee_init.into(), caller_expr.into()],
      false,
      self,
    );
    let mut await_call = self.wrapped_esm_init_call_expr(importee_idx, span, false, false);
    self.pass_tracked_caller(&mut await_call, importee_idx);
    ast::Expression::new_logical_expression(
      SPAN,
      dep_done,
      ast::LogicalOperator::Or,
      ast::Expression::new_await_expression(SPAN, await_call, self),
      self,
    )
  }

  /// `__esmGather(init_foo, init_bar) || await __esmGather();`: the preparation of
  /// `import defer * as ns from './foo'` in this module `bar`, when `foo` is TLA-tainted (spec
  /// `GatherAsynchronousTransitiveDependencies`). The importer waits for the modules with
  /// top-level await that a deferred access to `foo` can evaluate. `init_bar` is absent when this
  /// module is not tracked. `None` when `foo` is not TLA-tainted: the statement evaluates nothing.
  fn deferred_import_preparation_stmt(
    &mut self,
    rec_idx: ImportRecordIdx,
    importee_idx: ModuleIdx,
  ) -> Option<Statement<'ast>> {
    if self.prepared_through.is_some_and(|last| rec_idx <= last) {
      return None;
    }
    let preparation = |idx: ModuleIdx| {
      let info = &self.ctx.linking_infos[idx];
      (info.is_tla_or_contains_tla_dependency && info.import_defer_tracked_deps.is_some())
        .then_some(info.wrapper_ref)
        .flatten()
    };
    let first = preparation(importee_idx)?;
    let mut roots = FxIndexSet::default();
    if !self.is_transferred_import(rec_idx) {
      // Static requests precede the module body. Collect adjacent deferred ESM requests
      // in source order, without crossing an eager import or a moved initialization.
      for (idx, rec) in self.ctx.module.import_records.iter_enumerated().skip(rec_idx.index() + 1) {
        if rec.kind != ImportKind::Import {
          continue;
        }
        let Some(target) = rec.resolved_module else { break };
        if !rec.is_defer_phase()
          || self.is_transferred_import(idx)
          || self.ctx.modules[target]
            .as_normal()
            .is_none_or(|m| m.exports_kind == ExportsKind::CommonJs)
        {
          break;
        }
        if let Some(init) = preparation(target) {
          if roots.is_empty() {
            roots.insert(first);
          }
          roots.insert(init);
          self.prepared_through = Some(idx);
        }
      }
    }
    let init = if roots.len() <= 1 {
      self.finalized_expr_for_symbol_ref(first, false, false).0
    } else {
      let elements = roots
        .into_iter()
        .map(|symbol| self.finalized_expr_for_symbol_ref(symbol, false, false).0.into());
      Expression::new_array_expression(SPAN, allocator::Vec::from_iter_in(elements, self), self)
    };
    Some(Statement::new_expression_statement(
      SPAN,
      self.esm_gather_expr(init, DeferredRequest::Static),
      self,
    ))
  }

  /// Both forms skip the await for an empty gather. Static requests continue the importer’s
  /// evaluation walk. A dynamic request independently evaluates each gathered root.
  fn esm_gather_expr(
    &self,
    init_expr: Expression<'ast>,
    request: DeferredRequest,
  ) -> Expression<'ast> {
    let (helper, caller_expr) = match request {
      DeferredRequest::Static => ("__esmGather", self.tracked_caller_expr()),
      DeferredRequest::Dynamic => ("__esmGatherDynamic", None),
    };
    let mut gather = ast::CallExpression::new(
      SPAN,
      self.finalized_expr_for_runtime_symbol(helper),
      None,
      [],
      false,
      self,
    );
    gather.arguments.push(init_expr.into());
    if let Some(caller_expr) = caller_expr {
      gather.arguments.push(caller_expr.into());
    }
    let wait = ast::Expression::new_call_expression(
      SPAN,
      self.finalized_expr_for_runtime_symbol(helper),
      None,
      [],
      false,
      self,
    );
    ast::Expression::new_logical_expression(
      SPAN,
      ast::Expression::CallExpression(gather.into_in(self.allocator())),
      ast::LogicalOperator::Or,
      ast::Expression::new_await_expression(SPAN, wait, self),
      self,
    )
  }

  /// `(async (n) => <body>)()`, or `(async () => <body>)()` when `param` is `None`.
  fn async_arrow_iife(&self, param: Option<&str>, body: Expression<'ast>) -> Expression<'ast> {
    let mut params = oxc::allocator::Vec::with_capacity_in(1, self);
    if let Some(name) = param {
      params.push(ast::FormalParameter::new(
        SPAN,
        [],
        ast::BindingPattern::new_binding_identifier(
          SPAN,
          oxc::ast::ast::Str::from_str_in(name, self),
          self,
        ),
        None,
        None,
        false,
        None,
        false,
        false,
        self,
      ));
    }
    let arrow = Expression::new_arrow_function_expression(
      SPAN,
      true,
      None,
      ast::FormalParameters::boxed(
        SPAN,
        ast::FormalParameterKind::ArrowFormalParameters,
        params,
        None,
        self,
      ),
      None,
      ast::ArrowFunctionBody::from(body),
      self,
    );
    Expression::new_call_expression(
      SPAN,
      Expression::new_parenthesized_expression(SPAN, arrow, self),
      None,
      [],
      false,
      self,
    )
  }

  /// `n.<name>`
  fn chunk_namespace_member(name: &str, builder: &Self) -> Expression<'ast> {
    Expression::new_static_member_expression(
      SPAN,
      Expression::new_identifier(SPAN, "n", builder),
      IdentifierName::new(SPAN, oxc::ast::ast::Str::from_str_in(name, builder), builder),
      false,
      builder,
    )
  }

  /// The lowering of `import.defer('./foo')` when `foo` is an `import.defer()` target, and of
  /// `import('./foo')` when the chunk that holds `foo` does not evaluate it at load
  /// (`ChunkGraph::lazy_dynamic_defer_host`) or when `foo` is an `import.defer()` target with no
  /// wrapper. Each form calls `init_foo` itself.
  /// `<prep>` is `__esmGatherDynamic(init_foo) || await __esmGatherDynamic()`, only when a deferred access to
  /// `foo` can evaluate top-level await.
  /// - `import.defer('./foo')`, same chunk: `(async () => foo_deferred)()`, or
  ///   `(async () => (await 0, <prep>, foo_deferred))()`. `await 0` keeps the walk out of the
  ///   call: the spec gathers after the load, in a promise job.
  /// - `import.defer('./foo')`, other chunk:
  ///   `(async (n) => (n = await import('./chunk.js'), <prep on n.init_foo>, n.foo_deferred))()`.
  /// - `import('./foo')`, same chunk: `Promise.resolve().then(() => (init_foo(), foo_exports))`,
  ///   or `init_foo().then(() => foo_exports)` when `foo` is TLA-tainted.
  /// - `import('./foo')`, other chunk: `import('./chunk.js').then((n) => (n.init_foo(),
  ///   n.foo_exports))`, or `(async (n) => (n = await import('./chunk.js'), await n.init_foo(),
  ///   n.foo_exports))()` when `foo` is TLA-tainted.
  ///
  /// The `import.defer()` forms do not call `.then`: the spec does not call
  /// `Promise.prototype.then` (test262 `promise-prototype-then-not-called.js`).
  ///
  /// A JSON module has no interop wrapper (`unwrap_json_module`): it declares only data. Its
  /// `import()` forms are `Promise.resolve().then(() => foo_exports)` and
  /// `import('./chunk.js').then((n) => n.foo_exports)`. The chunk also exports `foo_deferred`, so
  /// the namespace of the chunk is not the namespace of `foo`. With `strictExecutionOrder`, the
  /// module can have an execution-order wrapper, and the chunk does not always call `init_foo()`
  /// at load (`preserve_strict_entry_signatures`). Then the forms call `init_foo` as above.
  fn rewrite_dynamic_import_of_defer_target(
    &self,
    expr: Option<&mut ast::ImportExpression<'ast>>,
    importee_idx: ModuleIdx,
    is_defer: bool,
  ) -> Option<Expression<'ast>> {
    let info = &self.ctx.linking_infos[importee_idx];
    // The interop wrapper, or the execution-order wrapper that `strictExecutionOrder` can give to
    // a module with no interop wrapper (a JSON module).
    let wrapper_ref =
      self.ctx.order_wrap_state.esm_init_target(importee_idx, info).map(|t| t.wrapper_ref);
    let namespace_ref = self.ctx.modules[importee_idx].namespace_object_ref()?;
    // Only `import.defer()` reads the deferred namespace object.
    let deferred_ref = if is_defer { Some(info.deferred_namespace_ref?) } else { None };
    let tla_tainted = info.is_tla_or_contains_tla_dependency;
    let needs_preparation =
      tla_tainted && info.import_defer_tracked_deps.is_some() && wrapper_ref.is_some();
    let host = if self.ctx.options.code_splitting.is_disabled() {
      self.ctx.chunk_idx
    } else {
      self.ctx.chunk_graph.module_to_chunk[importee_idx]?
    };

    if host == self.ctx.chunk_idx {
      if let Some(deferred_ref) = deferred_ref {
        let deferred = self.finalized_expr_for_symbol_ref(deferred_ref, false, false).0;
        let body = if let Some(wrapper_ref) = wrapper_ref.filter(|_| needs_preparation) {
          let init_expr = self.finalized_expr_for_symbol_ref(wrapper_ref, false, false).0;
          let mut expressions = oxc::allocator::Vec::with_capacity_in(3, self);
          expressions.push(Expression::new_await_expression(
            SPAN,
            Expression::new_number_0(SPAN, self),
            self,
          ));
          expressions.push(self.esm_gather_expr(init_expr, DeferredRequest::Dynamic));
          expressions.push(deferred);
          Expression::new_parenthesized_expression(
            SPAN,
            Expression::new_sequence_expression(SPAN, expressions, self),
            self,
          )
        } else {
          deferred
        };
        return Some(self.async_arrow_iife(None, body));
      }
      let namespace = self.finalized_expr_for_symbol_ref(namespace_ref, false, false).0;
      let Some(wrapper_ref) = wrapper_ref else {
        return Some(Expression::new_promise_resolve_then(namespace, self));
      };
      let init_expr = self.finalized_expr_for_symbol_ref(wrapper_ref, false, false).0;
      let init_call = Expression::new_call_expression(SPAN, init_expr, None, [], false, self);
      return Some(if tla_tainted {
        Expression::new_callee_then_call(init_call, namespace, self)
      } else {
        Expression::new_promise_resolve_then(
          Expression::new_seq_in_parens(init_call, namespace, self),
          self,
        )
      });
    }

    let expr = expr?;
    // `inline_common_chunk_module_bailout` keeps the chunk of an `import.defer()` target a file,
    // and a lazy host is an entry chunk. Thus the chunk has exports.
    debug_assert!(self.ctx.inline_state.record(host).is_none());
    let load_chunk =
      self.ctx.chunk_graph.deferred_import_facades.get(&host).copied().unwrap_or(host);
    let host_chunk = &self.ctx.chunk_graph.chunk_table[load_chunk];
    let name_of = |symbol_ref: SymbolRef| {
      host_chunk.exports_to_other_chunks.get(&symbol_ref).and_then(|names| names.first())
    };
    // `import()` and the preparation call `init_foo`.
    let init_name = match wrapper_ref {
      Some(wrapper_ref) if needs_preparation || !is_defer => Some(name_of(wrapper_ref)?),
      _ => None,
    };
    let namespace_name = name_of(namespace_ref)?;
    let deferred_name = match deferred_ref {
      Some(deferred_ref) => Some(name_of(deferred_ref)?),
      None => None,
    };
    let import_path = self.ctx.chunk.import_path_for(host_chunk);
    // `import('./chunk.js')`, or `require('./chunk.js')` in CommonJS output.
    let load_expr = if matches!(self.ctx.options.format, OutputFormat::Cjs) {
      ast::Expression::new_call_expression(
        SPAN,
        ast::Expression::new_identifier(SPAN, "require", self),
        None,
        [ast::Argument::new_string_literal(
          expr.span,
          oxc::ast::ast::Str::from_str_in(&import_path, self),
          None,
          self,
        )],
        false,
        self,
      )
    } else {
      self.rewrite_specifier(&mut expr.source, &import_path);
      expr.options = None;
      expr.phase = None;
      Expression::ImportExpression(expr.take_in_box(self))
    };

    if !is_defer && !tla_tainted {
      // `import('./chunk.js').then((n) => (n.init_foo(), n.foo_exports))`, or
      // `import('./chunk.js').then((n) => n.foo_exports)` for a JSON module with no wrapper.
      let load_expr = if matches!(self.ctx.options.format, OutputFormat::Cjs) {
        Expression::new_promise_resolve_then(load_expr, self)
      } else {
        load_expr
      };
      let init_name = init_name.map(CompactStr::as_str);
      return Some(Expression::CallExpression(
        CallExpression::new_then_call_esm_wrappers_with_namespace(
          load_expr,
          None,
          init_name.as_slice(),
          namespace_name.as_str(),
          self,
        ),
      ));
    }

    // `n = await import('./chunk.js')`. In CommonJS output, `await 0` first: `require()` loads
    // at once, and the module must not load in the call of `import.defer()`.
    let loaded = if matches!(self.ctx.options.format, OutputFormat::Cjs) {
      let mut expressions = oxc::allocator::Vec::with_capacity_in(2, self);
      expressions.push(Expression::new_await_expression(
        SPAN,
        Expression::new_number_0(SPAN, self),
        self,
      ));
      expressions.push(load_expr);
      Expression::new_parenthesized_expression(
        SPAN,
        Expression::new_sequence_expression(SPAN, expressions, self),
        self,
      )
    } else {
      Expression::new_await_expression(SPAN, load_expr, self)
    };
    let mut expressions = oxc::allocator::Vec::with_capacity_in(3, self);
    expressions.push(Expression::new_assignment_expression(
      SPAN,
      ast::AssignmentOperator::Assign,
      ast::AssignmentTarget::new_assignment_target_identifier(SPAN, "n", self),
      loaded,
      self,
    ));
    if let Some(deferred_name) = deferred_name {
      if let Some(init_name) = init_name.filter(|_| needs_preparation) {
        expressions.push(self.esm_gather_expr(
          Self::chunk_namespace_member(init_name, self),
          DeferredRequest::Dynamic,
        ));
      }
      expressions.push(Self::chunk_namespace_member(deferred_name, self));
    } else {
      // `await n.init_foo()`
      if let Some(init_name) = init_name {
        expressions.push(Expression::new_await_expression(
          SPAN,
          Expression::new_call_expression(
            SPAN,
            Self::chunk_namespace_member(init_name, self),
            None,
            [],
            false,
            self,
          ),
          self,
        ));
      }
      expressions.push(Self::chunk_namespace_member(namespace_name, self));
    }
    Some(self.async_arrow_iife(
      Some("n"),
      Expression::new_parenthesized_expression(
        SPAN,
        Expression::new_sequence_expression(SPAN, expressions, self),
        self,
      ),
    ))
  }

  /// A deferred read checks the tracked request graph or the isolated wrapper’s running sentinel.
  fn deferred_init_call_expr(&self, target: ModuleIdx) -> ast::Expression<'ast> {
    let target_info = &self.ctx.linking_infos[target];
    if target_info.deferred_self_check
      && let Some(wrapper) = target_info.wrapper_ref
    {
      return Expression::new_call_with_arg(
        self.finalized_expr_for_symbol_ref(wrapper, false, false).0,
        Expression::new_boolean_literal(SPAN, true, self),
        false,
        self,
      );
    }
    if target_info.import_defer_tracked_deps.is_some()
      && let Some(wrapper_ref) = target_info.wrapper_ref
    {
      return Expression::new_call_with_arg(
        self.finalized_expr_for_runtime_symbol("__esmDefer"),
        self.finalized_expr_for_symbol_ref(wrapper_ref, false, false).0,
        false,
        self,
      );
    }
    self.wrapped_esm_init_call_expr(target, SPAN, false, false)
  }

  /// Moves the `init_*()` calls of an init statement into `async_dep_inits` (without their
  /// `await`). Returns whether the statement was absorbed and must be dropped.
  fn collect_async_dep_inits(&mut self, stmt: &mut Statement<'ast>) -> bool {
    let Some(mut inits) = self.async_dep_inits.take() else { return false };
    let Statement::ExpressionStatement(expr_stmt) = stmt else { unreachable!() };
    let peel_await = |expr| match expr {
      Expression::AwaitExpression(await_expr) => await_expr.unbox().argument,
      expr => expr,
    };
    match &mut expr_stmt.expression {
      Expression::SequenceExpression(seq) => {
        inits.extend(seq.expressions.take_in(self).into_iter().map(peel_await));
      }
      expr => inits.push(peel_await(expr.take_in(self))),
    }
    self.async_dep_inits = Some(inits);
    true
  }

  /// Appends an init statement to `body`, unless an async wrapper takes its calls over.
  fn push_init_stmt(
    &mut self,
    body: &mut allocator::Vec<'ast, Statement<'ast>>,
    mut stmt: Statement<'ast>,
  ) {
    if !self.collect_async_dep_inits(&mut stmt) {
      body.push(stmt);
    }
  }

  fn order_cjs_carrier_init_call_expr(
    &self,
    key: OrderCjsCarrierKey,
    call_span: Span,
  ) -> ast::Expression<'ast> {
    let carrier = self
      .ctx
      .order_wrap_state
      .order_cjs_carrier(key)
      .expect("order CJS carrier call should have a target");
    let (wrapper_ref_expr, _) =
      self.finalized_expr_for_symbol_ref(carrier.wrapper_ref, false, false);
    ast::Expression::new_call_expression(call_span, wrapper_ref_expr, None, [], false, self)
  }

  fn wrapped_esm_init_target_wrapper_ref(&self, target: WrappedEsmInitTarget) -> SymbolRef {
    match target {
      WrappedEsmInitTarget::Module(module_idx) => {
        self
          .ctx
          .order_wrap_state
          .esm_init_target(module_idx, &self.ctx.linking_infos[module_idx])
          .expect("module init target should have a wrapper")
          .wrapper_ref
      }
      WrappedEsmInitTarget::CjsCarrier(key) => {
        self
          .ctx
          .order_wrap_state
          .order_cjs_carrier(key)
          .expect("CJS carrier init target should have a wrapper")
          .wrapper_ref
      }
      WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
        self.ctx.linking_infos[module_idx]
          .shared_deferred_eager_init
          .as_ref()
          .expect("shared deferred eager init target should have metadata")
          .symbol
      }
    }
  }

  fn wrapped_esm_init_target_call_expr(
    &self,
    target: WrappedEsmInitTarget,
    call_span: Span,
  ) -> ast::Expression<'ast> {
    match target {
      WrappedEsmInitTarget::Module(module_idx) => {
        self.wrapped_esm_init_call_expr(module_idx, call_span, true, false)
      }
      WrappedEsmInitTarget::CjsCarrier(key) => {
        self.order_cjs_carrier_init_call_expr(key, call_span)
      }
      WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
        self.shared_deferred_eager_init_call_expr(module_idx, call_span)
      }
    }
  }

  fn wrapped_esm_init_targets_with_namespace_expr(
    &self,
    targets: &[WrappedEsmInitTarget],
    namespace: ast::Expression<'ast>,
  ) -> ast::Expression<'ast> {
    if targets.is_empty() {
      return namespace;
    }
    let mut expressions = allocator::Vec::with_capacity_in(targets.len() + 1, self);
    expressions
      .extend(targets.iter().map(|target| self.wrapped_esm_init_target_call_expr(*target, SPAN)));
    expressions.push(namespace);
    ast::Expression::new_parenthesized_expression(
      SPAN,
      ast::Expression::new_sequence_expression(SPAN, expressions, self),
      self,
    )
  }

  /// Whether a wrapper symbol can be referenced from the chunk being finalized: it is either
  /// declared in this chunk or registered as a cross-chunk import — exactly the symbols
  /// deconfliction assigned a canonical name for. Finalizers run after cross-chunk imports are
  /// computed, so a synthesized call to any other wrapper would render as a bare identifier
  /// with no backing import (`ReferenceError` at runtime).
  ///
  /// When `inlineChunks` is active, `self.ctx.chunk` is the physical carrier file whose
  /// `canonical_names` merges its own symbols with every carried record's symbols and imports.
  /// Presence in `canonical_names` therefore cannot establish reachability across logical chunk
  /// boundaries: a wrapper owned by another inline record is reachable only through a bridge
  /// (`inline_bridge_member`), and a wrapper owned by a plain file is reachable from a carried
  /// record only if that record itself imports it (`imports_from_other_chunks`).
  ///
  /// Skipping the init call in that case is sound because cross-chunk registration pairs every
  /// live referenced binding with its required init companion: ordinary module bindings register
  /// their module wrapper, while a carrier namespace additionally registers its matching per-record
  /// carrier wrapper (`add_depended_symbol_with_wrapped_esm_init`). A wrapper absent here has no
  /// retained declaration or backing import, so synthesizing a call would be invalid.
  /// See internal-docs/inline-common-chunks/implementation.md ("Consumer references").
  fn wrapper_is_reachable_in_chunk(&self, wrapper_ref: SymbolRef) -> bool {
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(wrapper_ref);

    if self.ctx.inline_state.has_records()
      && let Some(owner) = self.ctx.symbol_db.get(canonical_ref).chunk_idx
      && owner != self.ctx.chunk_idx
    {
      if self.ctx.inline_state.is_record(owner) {
        return self.inline_bridge_member(canonical_ref).is_some();
      }
      if self.ctx.chunk_idx != self.ctx.file_idx {
        return self.ctx.chunk.canonical_names.contains_key(&canonical_ref)
          && self.ctx.chunk_graph.chunk_table[self.ctx.chunk_idx]
            .imports_from_other_chunks
            .get(&owner)
            .is_some_and(|items| {
              items
                .iter()
                .any(|item| self.ctx.symbol_db.canonical_ref_for(item.import_ref) == canonical_ref)
            });
      }
    }

    self.ctx.chunk.canonical_names.contains_key(&canonical_ref)
  }

  /// `Some((bridge, export_name))` when `canonical_ref` is owned by an inline common chunk record
  /// this module reads through a bridge: the reference renders as `bridge.export_name`, a live
  /// getter read. See internal-docs/inline-common-chunks/implementation.md ("Consumer references").
  fn inline_bridge_member(&self, canonical_ref: SymbolRef) -> Option<(&'me str, &'me str)> {
    let reader = InlineReader { file: self.ctx.file_idx, reader: self.ctx.chunk_idx };
    let (bridge, export_name) = self.ctx.inline_state.bridge_read(
      reader,
      canonical_ref,
      self.ctx.symbol_db,
      self.ctx.chunk_graph,
    )?;
    Some((bridge.as_str(), export_name.as_str()))
  }

  /// Optional calls and tagged templates need the same receiver check as ordinary calls
  /// when an identifier becomes a namespace or inline common chunk bridge member.
  fn identifier_becomes_member(&self, ident_ref: &ast::IdentifierReference<'ast>) -> bool {
    let Some(reference_id) = ident_ref.reference_id.get() else { return false };
    let Some(symbol_id) = self.scope.symbol_id_for(reference_id) else { return false };
    let symbol_ref: SymbolRef = (self.ctx.idx, symbol_id).into();
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(symbol_ref);
    self.ctx.symbol_db.get(canonical_ref).namespace_alias.is_some()
      || self.inline_bridge_member(canonical_ref).is_some()
  }

  /// A member expression that resolves to exactly a bridge member (`ns.f` where `f` is owned by a
  /// record this chunk reads), rewritten with the `this` guard for a callee position.
  fn try_rewrite_bridge_member_callee(
    &self,
    member_expr: &ast::MemberExpression<'ast>,
  ) -> Option<Expression<'ast>> {
    let MemberExprRefResolution {
      resolved: Some(object_ref),
      prop_and_related_span_list: props,
      target_commonjs_exported_symbol: target_commonjs_exported_symbol_meta,
      ..
    } = self.ctx.linking_info.resolved_member_expr_refs.get(&member_expr.node_id())?
    else {
      return None;
    };
    if !props.is_empty()
      || target_commonjs_exported_symbol_meta
        .is_some_and(|(symbol_ref, _, _)| self.ctx.constant_value_map.contains_key(&symbol_ref))
    {
      return None;
    }
    let canonical_ref = self.ctx.symbol_db.canonical_ref_resolving_namespace(*object_ref);
    self.inline_bridge_member(canonical_ref)?;
    // Keep the original node for `wrap_deferred_access`. Its (init(), bridge.f) sequence
    // both evaluates the target before the call and leaves the callee unbound.
    // See internal-docs/inline-common-chunks/implementation.md ("Deferred imports").
    if self.ctx.linking_info.deferred_access_targets.contains_key(&member_expr.node_id()) {
      return None;
    }
    let (expr, _) = self.finalized_expr_for_symbol_ref(
      *object_ref,
      true,
      target_commonjs_exported_symbol_meta
        .is_some_and(|(_symbol, keeps_default, _)| !keeps_default),
    );
    Some(expr)
  }

  /// Whether `rec_idx`'s finalized init statement moves to another module of the chunk
  /// (`Chunk::remove_map`) instead of staying here.
  fn is_transferred_import(&self, rec_idx: ImportRecordIdx) -> bool {
    self.ctx.chunk.remove_map.get(&self.ctx.idx).is_some_and(|recs| recs.contains(&rec_idx))
  }

  /// The chunk of this module initializes the lazy host of `importee_idx` right after its import
  /// of the host (`plan_lazy_host_inits`), so the body does not call `init_x()`.
  /// See internal-docs/import-defer/implementation.md ("Init after the import of a host").
  fn is_lazy_host_init_moved(&self, importee_idx: ModuleIdx) -> bool {
    self.ctx.chunk_graph.lazy_host_inits.moved_calls.contains(&(self.ctx.idx, importee_idx))
  }

  /// Whether this module keeps the init statement of `rec_idx`, and another module of the chunk
  /// also gets the bare init call (`Chunk::copy_map`).
  fn is_copied_import(&self, rec_idx: ImportRecordIdx) -> bool {
    self.ctx.chunk.copy_map.get(&self.ctx.idx).is_some_and(|recs| recs.contains(&rec_idx))
  }

  /// Captures the finalized `stmt` when its record is transferred, and returns whether it should
  /// be removed here. `finalize_modules` prepends it to the recipient after every finalizer ran.
  /// A copied record keeps `stmt`, and the recipient gets only the init call.
  /// See internal-docs/ast-mutation/implementation.md ("Transferred Finalized Imports").
  fn transfer_import_stmt(&mut self, rec_idx: ImportRecordIdx, stmt: &Statement<'ast>) -> bool {
    if self.is_copied_import(rec_idx) {
      let fragment = match self.ctx.module.import_records[rec_idx].resolved_module {
        // The importer keeps `var import_foo = __toESM(require_foo())`. The recipient gets
        // `require_foo()`.
        Some(importee) if matches!(self.ctx.linking_infos[importee].wrap_kind(), WrapKind::Cjs) => {
          let init_call = self.cjs_import_init_expr(importee, false);
          transferred_import_ast(&Statement::new_expression_statement(SPAN, init_call, self))
        }
        _ => transferred_import_ast(stmt),
      };
      self.transferred_import_record.push((rec_idx, fragment));
      return false;
    }
    if !self.is_transferred_import(rec_idx) {
      return false;
    }
    self.transferred_import_record.push((rec_idx, transferred_import_ast(stmt)));
    true
  }

  /// The star export whose synthesized exports are declared at `rec_idx`, when `rec_idx` is the first included, non-deferred `import` of the same CommonJS module.
  fn cjs_star_record_read_at(&self, rec_idx: ImportRecordIdx) -> Option<ImportRecordIdx> {
    if !self.ctx.module.has_star_export() {
      return None;
    }
    let records = &self.ctx.module.import_records;
    let target = records[rec_idx].resolved_module;
    let star_rec_idx = records.iter_enumerated().find_map(|(idx, rec)| {
      (rec.meta.contains(ImportRecordMeta::CjsStarNamedExports) && rec.resolved_module == target)
        .then_some(idx)
    })?;
    let first = self.ctx.stmt_infos.iter_enumerated().find_map(|(stmt_idx, stmt_info)| {
      if !self.ctx.linking_info.stmt_info_included.has_bit(stmt_idx) {
        return None;
      }
      stmt_info.import_records.iter().copied().find(|&idx| {
        let rec = &records[idx];
        rec.kind == ImportKind::Import && rec.resolved_module == target && !rec.is_defer_phase()
      })
    })?;
    (first == rec_idx).then_some(star_rec_idx)
  }

  /// Node reads the named exports of a CommonJS module when an `import` first loads the module, so
  /// the exports synthesized for a star export of it read their values right after `require`:
  /// `var import_foo = require_foo(), a = __cjsExport(import_foo, "a");`
  fn declare_cjs_star_named_exports(
    &self,
    stmt: &mut Statement<'ast>,
    rec_idx: ImportRecordIdx,
    namespace_name: &str,
  ) {
    let Statement::VariableDeclaration(decl) = stmt else { unreachable!() };
    for import in self.ctx.module.named_imports.values() {
      let Specifier::Literal(name) = &import.imported else { continue };
      if import.record_idx != rec_idx {
        continue;
      }
      let namespace = Expression::new_id_ref_expr(SPAN, namespace_name, self);
      let key = Expression::new_string_literal(SPAN, ast::Str::from_str_in(name, self), None, self);
      let init = Expression::new_call_expression(
        SPAN,
        self.finalized_expr_for_runtime_symbol("__cjsExport"),
        None,
        allocator::Vec::from_iter_in([namespace.into(), key.into()], self),
        false,
        self,
      );
      let binding = ast::Str::from_str_in(self.canonical_name_for(import.imported_as), self);
      decl.declarations.push(ast::VariableDeclarator::new(
        SPAN,
        ast::BindingPattern::new_binding_identifier(SPAN, binding, self),
        None,
        Some(init),
        false,
        self,
      ));
    }
  }

  fn wrapped_esm_init_stmt_for_import_record(
    &mut self,
    rec_idx: ImportRecordIdx,
  ) -> Option<Statement<'ast>> {
    // A second `AstBuilder` sharing the program counter lets the `&mut self` iterator
    // below stay borrowed while we still construct nodes through `ast_builder`. That decouples node
    // construction from the borrow without the throwaway heap `Vec` the previous `.collect()`
    // needed: the common 0/1 cases now allocate nothing, and only the rare sequence case
    // allocates — straight in the arena.
    let ast_builder = AstBuilder::from_counter(self.allocator(), self.ast_builder.counter());
    let targets = collect_wrapped_esm_init_targets_for_import_record(
      &WrappedEsmInitTargetContext {
        importer: self.ctx.module,
        importer_meta: self.ctx.linking_info,
        modules: self.ctx.modules,
        metas: self.ctx.linking_infos,
        stmt_infos: self.ctx.index_stmt_infos,
        symbol_db: self.ctx.symbol_db,
        constant_value_map: self.ctx.constant_value_map,
        inline_const_mode: self.ctx.options.optimization.inline_const.map(|config| config.mode),
        order_wrap_state: self.ctx.order_wrap_state,
        strict_execution_order: self.ctx.options.is_strict_execution_order_enabled(),
      },
      rec_idx,
      |symbol_ref| self.ctx.used_symbol_refs.contains(&symbol_ref),
      |wrapper_ref| self.wrapper_is_reachable_in_chunk(wrapper_ref),
      |forwarding_module_idx| {
        self.ctx.chunk_graph.module_to_chunk[forwarding_module_idx] == Some(self.ctx.chunk_idx)
      },
    );
    // A target here is behind a module with no wrapper. In an `import defer` closure, only a JSON
    // module has no wrapper, and `group_deferred_modules` keeps the wrapper of each module that
    // eager code reaches. Thus a target is not a member of a deferred group.
    let mut init_exprs = targets.into_iter().filter_map(|target| match target {
      WrappedEsmInitTarget::Module(module_idx) => {
        debug_assert!(!self.is_deferred_group_member(module_idx));
        if !self.generated_init_esm_importee_ids.insert(module_idx)
          || self.is_lazy_host_init_moved(module_idx)
        {
          return None;
        }
        Some(self.import_stmt_init_expr(module_idx, SPAN))
      }
      WrappedEsmInitTarget::CjsCarrier(key) => {
        if !self.generated_order_cjs_carriers.insert(key) {
          return None;
        }
        Some(self.order_cjs_carrier_init_call_expr(key, SPAN))
      }
      WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
        if !self.generated_init_esm_importee_ids.insert(module_idx) {
          return None;
        }
        Some(self.shared_deferred_eager_init_call_expr(module_idx, SPAN))
      }
    });
    // Drive the iterator by hand. Every branch consumes it to exhaustion, so both the module and
    // carrier dedup sets observe every target regardless of how many statements we end up emitting.
    let first = init_exprs.next()?;
    let Some(second) = init_exprs.next() else {
      return Some(ast::Statement::new_expression_statement(SPAN, first, &ast_builder));
    };
    let mut exprs = oxc::allocator::Vec::with_capacity_in(2, &ast_builder);
    exprs.push(first);
    exprs.push(second);
    exprs.extend(init_exprs);
    Some(ast::Statement::new_expression_statement(
      SPAN,
      ast::Expression::new_sequence_expression(SPAN, exprs, &ast_builder),
      &ast_builder,
    ))
  }

  /// Off-strict, initialize the ESM-wrapped modules backing this entry's re-exported bindings
  /// before the entry module's own body: ESM evaluates dependencies (including re-export
  /// sources) before the importer's body, but when every connecting statement is tree-shaken no
  /// statement position owns those `init_*()` calls (issue #10543). Only the missing ones are
  /// prepended — a module already initialized at an included statement position keeps that call
  /// (the shared `generated_init_esm_importee_ids` dedup). Facade entry chunks (entry hosted in
  /// another chunk, so no body renders here) take the `render_wrapped_entry_chunk` path instead.
  /// Wrapped entries initialize their dependencies through their own wrapper in source order
  /// and do not need this fallback.
  fn entry_reexported_wrapper_init_prelude(&mut self) -> Vec<Statement<'ast>> {
    if self.ctx.options.is_strict_execution_order_enabled() {
      return vec![];
    }
    let ChunkKind::EntryPoint { module: entry_id, .. } = self.ctx.chunk.kind else {
      return vec![];
    };
    if entry_id != self.ctx.idx || !matches!(self.ctx.wrapper_mode(), ModuleWrapperMode::None) {
      return vec![];
    }
    let inits = collect_entry_reexported_wrapper_inits(
      entry_id,
      self.ctx.linking_info,
      self.ctx.linking_infos,
      self.ctx.modules,
      self.ctx.symbol_db,
      Some(&self.ctx.chunk.canonical_names),
    );
    let mut stmts = vec![];
    for init in inits {
      if !self.generated_init_esm_importee_ids.insert(init.owner) {
        continue;
      }
      let init_expr = self.wrapped_esm_init_call_expr(init.owner, SPAN, true, true);
      stmts.push(ast::Statement::new_expression_statement(SPAN, init_expr, self));
    }
    stmts
  }

  /// `__toESM(require_foo())`, or `require_foo()` when `needs_toesm` is false. The importee is a
  /// `WrapKind::Cjs` module.
  pub(crate) fn cjs_import_init_expr(
    &self,
    importee_idx: ModuleIdx,
    needs_toesm: bool,
  ) -> Expression<'ast> {
    // `require_foo`
    let (importee_wrapper_ref_name, hint) = self.finalized_expr_for_symbol_ref(
      self.ctx.linking_infos[importee_idx].wrapper_ref.unwrap(),
      false,
      false,
    );
    let require_call = if hint.contains(FinalizedExprProcessHint::FromCjsWrapKindEntry) {
      importee_wrapper_ref_name
    } else {
      ast::Expression::new_call_expression(SPAN, importee_wrapper_ref_name, None, [], false, self)
    };
    if needs_toesm {
      // `__toESM`
      let to_esm_fn_name = self.finalized_expr_for_runtime_symbol("__toESM");
      Expression::new_to_esm_wrapper(
        to_esm_fn_name,
        require_call,
        self.ctx.module.should_consider_node_esm_spec_for_static_import(),
        self,
      )
    } else {
      require_call
    }
  }

  /// `import_x || (import_x = __toESM(require_x()))`: the namespace of the CommonJS module that
  /// `import defer * as ns` targets. The first evaluation assigns `import_x`, so that all
  /// accesses of the record read one namespace object. For an external module in CommonJS
  /// output: `import_ext || (import_ext = __toESMCached("ext", require("ext")))`.
  /// Shared bundled records cache a reader in the binding. Only that reader can decide
  /// whether the current exports are complete enough to cache.
  pub(crate) fn cjs_deferred_namespace_binding(
    &self,
    rec_idx: ImportRecordIdx,
  ) -> Option<(Expression<'ast>, bool)> {
    let rec = &self.ctx.module.import_records[rec_idx];
    let target = rec.resolved_module?;
    let namespace_name = self.canonical_name_for(rec.namespace_ref);
    // The record is an `import defer * as ns`, and a namespace import always needs interop. The
    // linker keeps `__toESM` by the same rule. `cjs_import_init_expr` keeps the interop mode of
    // the importer. See internal-docs/import-defer/implementation.md.
    let shared = self.ctx.linking_infos[target].shared_deferred_cjs_target;
    let init_expr = match &self.ctx.modules[target] {
      Module::Normal(module) if shared => self.cjs_namespace_helper_call(
        "__cjsNamespace",
        self.bundled_cjs_cache_key(module.exec_order),
        Expression::new_arrow_returning(self.cjs_import_init_expr(target, false), self),
        self.ctx.module.should_consider_node_esm_spec_for_static_import(),
      ),
      Module::Normal(_) => self.cjs_import_init_expr(target, true),
      Module::External(external) => self.external_require_expr(external, true),
    };
    let assignment = Expression::new_assignment_expression(
      SPAN,
      ast::AssignmentOperator::Assign,
      ast::AssignmentTarget::new_assignment_target_identifier(
        SPAN,
        oxc::ast::ast::Str::from_str_in(namespace_name, self),
        self,
      ),
      init_expr,
      self,
    );
    Some((
      Expression::new_logical_expression(
        SPAN,
        Expression::new_id_ref_expr(SPAN, namespace_name, self),
        ast::LogicalOperator::Or,
        Expression::new_parenthesized_expression(SPAN, assignment, self),
        self,
      ),
      shared,
    ))
  }

  /// `require("ext")`, or `__toESMCached("ext", require("ext"))` when `needs_interop`: the lazy
  /// load of an external module in CommonJS output, for `import defer` and for a module of a
  /// deferred closure. `__toESMCached` gives one namespace object for all loads of the external.
  fn external_require_expr(
    &self,
    external: &rolldown_common::ExternalModule,
    needs_interop: bool,
  ) -> Expression<'ast> {
    let file_name = external.get_file_name(self.ctx.resolved_paths);
    let import_path = external.import_path_from_file_name(self.ctx.chunk, file_name.clone());
    let require_call = Expression::new_call_with_arg(
      ast::Expression::new_identifier(SPAN, "require", self),
      Expression::new_string_literal(
        SPAN,
        oxc::ast::ast::Str::from_str_in(&import_path, self),
        None,
        self,
      ),
      false,
      self,
    );
    if !needs_interop {
      return require_call;
    }
    self.cjs_namespace_helper_call(
      "__toESMCached",
      self.external_cjs_cache_key(&file_name),
      require_call,
      self.ctx.module.should_consider_node_esm_spec_for_static_import(),
    )
  }

  fn external_cjs_cache_key(&self, file_name: &str) -> ast::Argument<'ast> {
    ast::Argument::new_string_literal(
      SPAN,
      oxc::ast::ast::Str::from_str_in(file_name, self),
      None,
      self,
    )
  }

  fn bundled_cjs_cache_key(&self, exec_order: u32) -> ast::Argument<'ast> {
    ast::Argument::new_numeric_literal(SPAN, exec_order.into(), None, self)
  }

  /// The stable key is the resolved filename for an external or the execution order for
  /// a bundled module. The second argument is either its exports or a lazy load function.
  fn cjs_namespace_helper_call(
    &self,
    helper: &str,
    key: ast::Argument<'ast>,
    exports_expr: Expression<'ast>,
    node_mode: bool,
  ) -> Expression<'ast> {
    let mut args = oxc::allocator::Vec::with_capacity_in(3, self);
    args.push(key);
    args.push(ast::Argument::from(exports_expr));
    if node_mode {
      args.push(ast::Argument::new_numeric_literal(SPAN, 1.0, None, self));
    }
    ast::Expression::new_call_expression_with_pure(
      SPAN,
      self.finalized_expr_for_runtime_symbol(helper),
      None,
      args,
      false,
      true,
      self,
    )
  }

  fn deferred_ns_cached_call(
    &self,
    key: ast::Argument<'ast>,
    namespace: Expression<'ast>,
    node_mode: bool,
  ) -> Expression<'ast> {
    self.cjs_namespace_helper_call(
      "__deferNsCached",
      key,
      Expression::new_arrow_returning(namespace, self),
      node_mode,
    )
  }

  /// The import of an external module in a module of a deferred closure, CommonJS output. The
  /// statement stays at its position, so the external loads when the module evaluates, not when
  /// the chunk loads:
  /// - `import 'ext'`: `require("ext");`.
  /// - Other imports and re-exports: `var import_ext = require("ext");`, or
  ///   `var import_ext = __toESMCached("ext", require("ext"));` for a default or namespace import.
  ///   The imports of the module read `import_ext` (`bind_imports_and_exports`).
  fn lazy_external_import_stmt(
    &self,
    stmt: &Statement<'ast>,
    rec_idx: ImportRecordIdx,
    external: &rolldown_common::ExternalModule,
  ) -> Statement<'ast> {
    let is_bare_import = stmt
      .as_import_declaration()
      .is_some_and(|decl| decl.specifiers.as_ref().is_none_or(|specifiers| specifiers.is_empty()));
    if is_bare_import {
      return ast::Statement::new_expression_statement(
        SPAN,
        self.external_require_expr(external, false),
        self,
      );
    }
    let rec = &self.ctx.module.import_records[rec_idx];
    Statement::new_var_decl(
      self.canonical_name_for(rec.namespace_ref),
      self.external_require_expr(external, import_record_needs_interop(self.ctx.module, rec_idx)),
      self,
    )
  }

  /// `__reExport(x_exports, importee_expr)` for `export * from 'ext'` in non-ESM output.
  fn external_re_export_stmt(&self, importee_expr: Expression<'ast>) -> Statement<'ast> {
    let (importer_namespace_ref_expr, _) =
      self.finalized_expr_for_symbol_ref(self.ctx.module.namespace_object_ref, false, false);
    let re_export_call_expr = CallExpression::new_re_export_call(
      self.finalized_expr_for_runtime_symbol("__reExport"),
      importer_namespace_ref_expr,
      importee_expr,
      self,
    );
    ast::Statement::new_expression_statement(
      SPAN,
      Expression::CallExpression(re_export_call_expr.into_in(self.allocator())),
      self,
    )
  }

  /// `__reExport(x_exports, require("ext"))` for `export * from 'ext'` in CommonJS output.
  fn cjs_external_re_export_stmt(
    &self,
    importee: &rolldown_common::ExternalModule,
  ) -> Statement<'ast> {
    self.external_re_export_stmt(self.external_require_expr(importee, false))
  }

  /// Whether this module loads its external modules lazily: CommonJS output, and the module is in
  /// a deferred closure (`import defer`).
  fn loads_externals_lazily(&self) -> bool {
    matches!(self.ctx.options.format, OutputFormat::Cjs)
      && self.ctx.linking_info.wrapped_by_import_defer
  }

  /// The declaration of `import_x` for `import defer * as ns from './x'`, where `./x` is a
  /// CommonJS module: `var import_x;`. The first deferred access assigns it
  /// (`wrap_deferred_access`). When tree shaking keeps the deferred namespace object of the
  /// record (an escape of `ns` reads it), the declaration also has the object:
  /// `var import_x, x_deferred = __deferNs(() => import_x || (import_x = __toESM(require_x())));`.
  /// An external module in CommonJS output gets its object from `deferred_ns_cached_call`.
  /// A symbol in `merged_deferred_cjs_namespace_refs` is not declared here: the first record of
  /// its group declares the binding, under the name of the canonical symbol.
  /// Returns `None` when the record declares neither symbol.
  fn deferred_cjs_import_decl(
    &self,
    rec_idx: ImportRecordIdx,
    namespace_name: &str,
  ) -> Option<Statement<'ast>> {
    let merged = &self.ctx.chunk_graph.merged_deferred_cjs_namespace_refs;
    let rec = &self.ctx.module.import_records[rec_idx];
    let mut decl = (!merged.contains(&rec.namespace_ref))
      .then(|| Statement::new_var_decl_no_init(namespace_name, self));
    let meta = self.ctx.linking_info;
    let Some(deferred) = meta.deferred_cjs_namespaces.get(&rec_idx) else { return decl };
    if !meta.stmt_info_included.has_bit(deferred.stmt_info_idx)
      || merged.contains(&deferred.symbol_ref)
    {
      return decl;
    }
    let Some((init_body, shared)) = self.cjs_deferred_namespace_binding(rec_idx) else {
      return decl;
    };
    let target = rec.resolved_module?;
    let deferred_ns = if shared {
      Expression::new_call_with_arg(
        self.finalized_expr_for_runtime_symbol("__deferCJS"),
        init_body,
        true,
        self,
      )
    } else if let Module::External(external) = &self.ctx.modules[target] {
      self.deferred_ns_cached_call(
        self.external_cjs_cache_key(&external.get_file_name(self.ctx.resolved_paths)),
        init_body,
        self.ctx.module.should_consider_node_esm_spec_for_static_import(),
      )
    } else {
      let mut call = CallExpression::new(
        SPAN,
        self.finalized_expr_for_runtime_symbol("__deferNs"),
        None,
        [],
        false,
        self,
      );
      call.pure = true;
      call.arguments.push(Expression::new_arrow_returning(init_body, self).into());
      Expression::CallExpression(call.into_in(self.allocator()))
    };
    let deferred_decl =
      Statement::new_var_decl(self.canonical_name_for(deferred.symbol_ref), deferred_ns, self);
    match (&mut decl, deferred_decl) {
      (
        Some(Statement::VariableDeclaration(decl)),
        Statement::VariableDeclaration(mut deferred_decl),
      ) => decl.declarations.append(&mut deferred_decl.declarations),
      (None, deferred_decl) => decl = Some(deferred_decl),
      _ => {}
    }
    decl
  }

  /// If return true the import stmt should be removed,
  /// or transform the import stmt to target form.
  fn transform_or_remove_import_export_stmt(
    &mut self,
    stmt: &mut Statement<'ast>,
    rec_idx: ImportRecordIdx,
  ) -> bool {
    if self.ctx.order_wrap_state.is_consumer_local_reexport_route(self.ctx.idx) {
      return true;
    }
    let rec = &self.ctx.module.import_records[rec_idx];
    let Some(resolved_module_idx) = rec.resolved_module else { return true };
    let importee = match &self.ctx.modules[resolved_module_idx] {
      Module::Normal(importee) => importee,
      Module::External(external) => {
        // `import defer * as ns from 'ext'` in CommonJS output loads `ext` lazily: `var import_ext,
        // ext_deferred = __deferNsCached("ext", () => import_ext || (import_ext = ...))`.
        if rec.is_defer_phase() && matches!(self.ctx.options.format, OutputFormat::Cjs) {
          let Some(decl) =
            self.deferred_cjs_import_decl(rec_idx, self.canonical_name_for(rec.namespace_ref))
          else {
            return true;
          };
          *stmt = decl;
          return false;
        }
        if self.loads_externals_lazily() {
          *stmt = self.lazy_external_import_stmt(stmt, rec_idx, external);
          return false;
        }
        return true;
      }
    };
    let importee_linking_info = &self.ctx.linking_infos[importee.idx];
    // A consumer-local barrel is a routing waypoint even when linking already gave it an ESM
    // interop wrapper (for example, because an outer CommonJS module requires its namespace).
    // Calling that shared wrapper would re-couple every retained route and, after CJS carrier
    // extraction, can leave the namespace getters ahead of the carrier initialization. Resolve
    // the record through the same per-consumer target view used by registration instead.
    if self.ctx.order_wrap_state.is_consumer_local_reexport_route(importee.idx) {
      if record_is_init_obligation(
        ObligationPurpose::Emit,
        self.ctx.order_wrap_state,
        self.ctx.module,
        rec,
        rec_idx,
        true,
      ) && let Some(init_stmt) = self.wrapped_esm_init_stmt_for_import_record(rec_idx)
      {
        *stmt = init_stmt;
        return self.collect_async_dep_inits(stmt);
      }
      return true;
    }
    match importee_linking_info.wrap_kind() {
      WrapKind::None => {
        // Emission consumes the shared obligation gate; this transform only runs for *included*
        // statements (excluded ones take `remove_unused_top_level_stmt`'s early branch).
        if record_is_init_obligation(
          ObligationPurpose::Emit,
          self.ctx.order_wrap_state,
          self.ctx.module,
          rec,
          rec_idx,
          true,
        ) && let Some(init_stmt) = self.wrapped_esm_init_stmt_for_import_record(rec_idx)
        {
          *stmt = init_stmt;
          return self.collect_async_dep_inits(stmt);
        }
        // Remove this statement by ignoring it
      }
      WrapKind::Cjs => {
        let carrier_key = OrderCjsCarrierKey { importer: self.ctx.idx, record: rec_idx };
        if self.ctx.order_wrap_state.has_order_cjs_carrier(carrier_key) {
          debug_assert!(!self.is_transferred_import(rec_idx) && !self.is_copied_import(rec_idx));
          return true;
        }
        // Check if this CJS module's namespace can be merged with other imports
        let merge_info = self.ctx.safely_merge_cjs_ns_map.get(&resolved_module_idx);

        // Consider user reference a module use relative path e.g.
        // ```js
        // import React from './node_modules/react/index.js';
        // ```
        // The first importer in the chunk declares the namespace of each interop mode.
        let mut other_mode_namespace = None;
        if let Some(info) = merge_info {
          let cjs_ns_map = &self.ctx.chunk_graph.finalized_cjs_ns_map_idx_vec[self.ctx.chunk_idx];
          if let Some(symbol_ref_to_be_merged) = cjs_ns_map.get(&rec.namespace_ref) {
            if symbol_ref_to_be_merged != &rec.namespace_ref {
              return true;
            }
            other_mode_namespace = info
              .namespace_refs
              .iter()
              .copied()
              .find(|ns| *ns != rec.namespace_ref && cjs_ns_map.get(ns) == Some(ns));
            if other_mode_namespace.is_some_and(|ns| {
              self.ctx.modules[ns.owner].exec_order() < self.ctx.module.exec_order
            }) {
              return true;
            }
          }
        }

        // `import_foo`
        let binding_name_for_wrapper_call_ret = self.canonical_name_for(rec.namespace_ref);
        if rec.is_defer_phase() {
          // Another record of the chunk declares both symbols.
          let Some(decl) =
            self.deferred_cjs_import_decl(rec_idx, binding_name_for_wrapper_call_ret)
          else {
            return true;
          };
          *stmt = decl;
        } else {
          // Replace the statement with something like `var import_foo = __toESM(require_foo())`
          // or `var import_foo = require_foo()` if only named imports are used
          // Check if we need __toESM or can use require_foo() directly
          let needs_toesm = if let Some(info) = merge_info {
            info.needs_interop
          } else {
            import_record_needs_interop(self.ctx.module, rec_idx)
          };
          let init_expr = self.cjs_import_init_expr(resolved_module_idx, needs_toesm);
          *stmt = Statement::new_var_decl(binding_name_for_wrapper_call_ret, init_expr, self);
          if let Some(ns) = other_mode_namespace
            && let Statement::VariableDeclaration(decl) = stmt
          {
            let node_mode = self.ctx.modules[ns.owner]
              .as_normal()
              .expect("namespace owner is a normal module")
              .should_consider_node_esm_spec_for_static_import();
            let to_esm = self.finalized_expr_for_runtime_symbol("__toESM");
            let require_call = self.cjs_import_init_expr(resolved_module_idx, false);
            let init = Expression::new_to_esm_wrapper(to_esm, require_call, node_mode, self);
            let name = ast::Str::from_str_in(self.canonical_name_for(ns), self);
            let id = ast::BindingPattern::new_binding_identifier(SPAN, name, self);
            let declarator = ast::VariableDeclarator::new(SPAN, id, None, Some(init), false, self);
            decl.declarations.push(declarator);
          }
          if let Some(star_rec_idx) = self.cjs_star_record_read_at(rec_idx) {
            self.declare_cjs_star_named_exports(
              stmt,
              star_rec_idx,
              binding_name_for_wrapper_call_ret,
            );
          }
        }

        if self.transfer_import_stmt(rec_idx, stmt) {
          return true;
        }
        // A dependency can read this binding before the async wrapper runs its body.
        if self.async_dep_inits.is_some() {
          let Statement::VariableDeclaration(decl) = stmt else { unreachable!() };
          let (expr, bindings) = self
            .var_declaration_to_expr_seq_and_bindings(decl, TraverseState::TopLevel)
            .expect("the CommonJS import declaration must be hoistable");
          self.top_level_var_bindings.extend(bindings);
          *stmt = Statement::new_expression_statement(SPAN, expr, self);
          return self.collect_async_dep_inits(stmt);
        }
        // `var import_foo = ...`, or for a deferred import that keeps its namespace object,
        // `var import_foo, foo_deferred = __deferNs(...)`. A declaration with no initializer
        // writes nothing in the body.
        if matches!(
          stmt,
          Statement::VariableDeclaration(decl)
            if decl.declarations.iter().any(|declarator| declarator.init.is_some())
        ) {
          self.pending_group_init = self.record_group_init();
        }
        return false;
      }
      // Replace the import statement with `init_foo()` if `ImportDeclaration` is not a plain import
      // or the importee have side effects.
      WrapKind::Esm => {
        // A deferred import evaluates nothing at its statement. Each deferred access calls the
        // init instead. A TLA-tainted target first gets its preparation.
        if rec.is_defer_phase() {
          let Some(preparation) = self.deferred_import_preparation_stmt(rec_idx, importee.idx)
          else {
            return true;
          };
          *stmt = preparation;
        } else {
          if matches!(
            importee_linking_info.concatenated_wrapped_module_kind,
            ConcatenateWrappedModuleKind::Inner
          ) {
            self.record_group_member(importee.idx);
            return true;
          }
          if self.generated_init_esm_importee_ids.contains(&importee.idx) {
            return true;
          }
          self.generated_init_esm_importee_ids.insert(importee.idx);
          if self.is_lazy_host_init_moved(importee.idx) {
            return true;
          }
          // `init_foo()` / `await init_foo()`
          let init_expr = self.import_stmt_init_expr(importee.idx, stmt.span());
          if !self.is_transferred_import(rec_idx) {
            self.record_group_init_call(importee.idx, &init_expr);
          }
          *stmt = ast::Statement::new_expression_statement(SPAN, init_expr, self);
        }

        return self.transfer_import_stmt(rec_idx, stmt) || self.collect_async_dep_inits(stmt);
      }
    }
    true
  }

  /// Mark calls to side-effect-free functions pure. Pass the callee flag when rewriting
  /// identifiers so a new member access gets a `this` guard whenever the receiver can matter.
  fn rewrite_call_callee(&self, call_expr: &mut ast::CallExpression<'ast>) {
    if let Some(ident_ref) = call_expr.callee.as_identifier_mut() {
      let is_pure_function = ident_ref
        .reference_id
        .get()
        .and_then(|ref_id| self.scope.scoping().get_reference(ref_id).symbol_id())
        .map(|id| {
          let symbol_ref = self.ctx.symbol_db.canonical_ref_for((self.ctx.idx, id).into());
          // The linker checks argument reads and uses of the result for separate exports and
          // parameter-returning functions. The minifier can discard those effects if we mark the
          // call pure here.
          symbol_ref.is_side_effect_free_function(self.ctx.symbol_db, self.ctx.modules)
            && symbol_ref.is_not_reassigned(self.ctx.symbol_db)
            && !symbol_ref.flags(self.ctx.symbol_db).is_some_and(|flags| {
              flags
                .intersects(SymbolRefFlags::ExportedSeparately | SymbolRefFlags::ReturnsParameter)
            })
        })
        .unwrap_or(false);
      if is_pure_function {
        call_expr.pure = true;
      }
      if let Some(new_expr) = self.try_rewrite_identifier_reference_expr(ident_ref, true) {
        call_expr.callee = new_expr;
      }
    } else if let Some(new_callee) = self.try_rewrite_member_callee(&call_expr.callee) {
      call_expr.callee = new_callee;
    }
  }

  /// A bare identifier can become a member during linking. An existing member expression
  /// keeps its receiver unless it resolves to a bridge member, including `(ns?.f)`.
  fn try_rewrite_member_callee(&self, callee: &ast::Expression<'ast>) -> Option<Expression<'ast>> {
    match callee {
      ast::Expression::Identifier(ident_ref) if self.identifier_becomes_member(ident_ref) => {
        self.try_rewrite_identifier_reference_expr(ident_ref, true)
      }
      ast::Expression::ChainExpression(chain) => chain
        .expression
        .as_member_expression()
        .and_then(|member_expr| self.try_rewrite_bridge_member_callee(member_expr)),
      callee => callee
        .as_member_expression()
        .and_then(|member_expr| self.try_rewrite_bridge_member_callee(member_expr)),
    }
  }

  /// `optimize_namespace_alias_transform` is a flag to determine whether optimize interop code with commonjs
  /// e.g.
  /// We could try to rewrite `import_cjs.default.exported` into `import_cjs.exported`
  fn finalized_expr_for_symbol_ref(
    &self,
    symbol_ref: SymbolRef,
    preserve_this_semantic_if_needed: bool,
    optimize_namespace_alias_transform: bool,
  ) -> (ast::Expression<'ast>, FinalizedExprProcessHint) {
    debug_assert!(
      !(self.is_deferred_group_member(symbol_ref.owner)
        && self.ctx.linking_infos[symbol_ref.owner].wrapper_ref == Some(symbol_ref)),
      "{} refers to the init wrapper of {}, a member of a deferred group, which has no wrapper",
      self.ctx.module.stable_id,
      self.ctx.modules[symbol_ref.owner].stable_id()
    );
    if !symbol_ref.is_declared_in_root_scope(self.ctx.symbol_db) {
      // No fancy things on none root scope symbols
      return (
        Expression::new_id_ref_expr(SPAN, self.canonical_name_for(symbol_ref), self),
        FinalizedExprProcessHint::empty(),
      );
    }

    let mut canonical_ref = self.ctx.symbol_db.canonical_ref_for(symbol_ref);
    let mut canonical_symbol = self.ctx.symbol_db.get(canonical_ref);
    let namespace_alias = canonical_symbol.namespace_alias.as_ref();
    let mut needs_this_guard = false;
    if let Some(ns_alias) = namespace_alias {
      if let Some(expr) = self.try_inline_constant_from_namespace_alias(symbol_ref, ns_alias) {
        return expr;
      }
      // A direct call is shorter and keeps the property read live. Check the import
      // binding before following its alias, as each export has its own receiver semantics.
      needs_this_guard = preserve_this_semantic_if_needed
        && !canonical_ref
          .flags(self.ctx.symbol_db)
          .is_some_and(|flags| flags.contains(SymbolRefFlags::CjsFunctionNeverReadsThis));
      canonical_ref = ns_alias.namespace_ref;
      canonical_symbol = self.ctx.symbol_db.get(canonical_ref);
    }
    if let Some(meta) = self.ctx.constant_value_map.get(&canonical_ref) {
      if !self.ctx.options.optimization.is_inline_const_smart_mode()
        || (self.state.contains(TraverseState::SmartInlineConst) || meta.safe_to_inline)
      {
        return (
          meta.value.to_expression(self.ast_builder.builder()),
          FinalizedExprProcessHint::empty(),
        );
      }
    }
    let mut hint = FinalizedExprProcessHint::empty();
    let mut expr = if self.ctx.modules[canonical_ref.owner].is_external() {
      // For mixed-mode externals, ESM importers use the node-mode binding name
      if self.ctx.module.should_consider_node_esm_spec_for_static_import() {
        if let Some(node_mode_name) = self.ctx.chunk.node_mode_external_ns_names.get(&canonical_ref)
        {
          Expression::new_id_ref_expr(SPAN, node_mode_name.as_str(), self)
        } else {
          Expression::new_id_ref_expr(SPAN, self.canonical_name_for(canonical_ref), self)
        }
      } else {
        Expression::new_id_ref_expr(SPAN, self.canonical_name_for(canonical_ref), self)
      }
    } else if let Some((bridge, export_name)) = self.inline_bridge_member(canonical_ref) {
      needs_this_guard = preserve_this_semantic_if_needed;
      Expression::new_member_access_expr(bridge, export_name, self)
    } else {
      match self.ctx.options.format {
        rolldown_common::OutputFormat::Cjs => {
          let chunk_idx_of_canonical_symbol = canonical_symbol.chunk_idx.unwrap_or_else(|| {
            // Scoped symbols don't get assigned a `ChunkIdx`. There are skipped for performance reason, because they are surely
            // belong to the chunk they are declared in and won't link to other chunks.
            let symbol_name = canonical_ref.name(self.ctx.symbol_db);
            let module_id = self.ctx.modules[canonical_ref.owner].stable_id();
            panic!(
              "Symbol `{symbol_name}` in module `{module_id}` is not in any chunk, which is unexpected"
            );
          });
          let cur_chunk_idx = self.ctx.chunk_graph.module_to_chunk[self.ctx.idx]
            .expect("This module should be in a chunk");
          let is_symbol_in_other_chunk = cur_chunk_idx != chunk_idx_of_canonical_symbol;
          if is_symbol_in_other_chunk {
            let (expr, extra_hint) = self.finalized_expr_for_cross_chunk_symbol(
              cur_chunk_idx,
              chunk_idx_of_canonical_symbol,
              canonical_ref,
            );
            hint.insert(extra_hint);
            expr
          } else {
            Expression::new_id_ref_expr(SPAN, self.canonical_name_for(canonical_ref), self)
          }
        }
        _ => Expression::new_id_ref_expr(SPAN, self.canonical_name_for(canonical_ref), self),
      }
    };

    if let Some(ns_alias) = namespace_alias
      && !optimize_namespace_alias_transform
    {
      expr = Expression::new_member_expr_or_ident_ref(
        expr,
        &[MemberExprProp { name: ns_alias.property_name.clone(), span: SPAN, optional: false }],
        SPAN,
        self,
      );
    }

    if needs_this_guard {
      expr = Expression::new_seq_in_parens(
        ast::Expression::new_numeric_literal(SPAN, 0.0, Some("0".into()), self),
        expr,
        self,
      );
    }

    (expr, hint)
  }

  /// Generates the expression for accessing a symbol from another chunk in CJS output.
  ///
  /// In CJS output, cross-chunk symbol access uses `require()` bindings:
  /// - `import { foo } from 'foo'; console.log(foo);` becomes `console.log(require_foo.foo);`
  ///
  /// Returns the expression and any additional hints for processing.
  ///
  /// ## Cross-Chunk Symbol Resolution Matrix
  ///
  /// See `crates/rolldown/tests/rolldown/topics/exports/README.md` for the full test matrix.
  ///
  /// | # | Chunk Type | WrapKind | OutputExports | Export Name | Result |
  /// |---|------------|----------|---------------|-------------|--------|
  /// | 1 | Entry | Cjs | Default | default | `require_binding` |
  /// | 2 | Entry | Cjs | Named | default | `require_binding.default` |
  /// | 3 | Entry | Cjs | Named | named | `require_binding.default` (access wrapped module) |
  /// | 4 | Entry | Esm | Default | default | N/A (invalid: ESM wrap adds extra exports) |
  /// | 5 | Entry | Esm | Named | default | `require_binding.default` |
  /// | 6 | Entry | Esm | Named | named | `require_binding.exportName` |
  /// | 7 | Entry | None | Default | default | `require_binding` |
  /// | 8 | Entry | None | Named | default | `require_binding.default` |
  /// | 9 | Entry | None | Named | named | `require_binding.exportName` |
  /// | 10-15 | Common | * | Named | * | `require_binding.exportName` |
  fn finalized_expr_for_cross_chunk_symbol(
    &self,
    cur_chunk_idx: ChunkIdx,
    target_chunk_idx: ChunkIdx,
    canonical_ref: SymbolRef,
  ) -> (ast::Expression<'ast>, FinalizedExprProcessHint) {
    let require_binding = &self.ctx.chunk_graph.chunk_table[cur_chunk_idx]
      .require_binding_names_for_other_chunks[&target_chunk_idx];

    let chunk = &self.ctx.chunk_graph.chunk_table[target_chunk_idx];
    let meta = &self.ctx.linking_infos[canonical_ref.owner];
    if meta.is_native_namespace(&self.ctx.modules[canonical_ref.owner], canonical_ref) {
      let namespace = if matches!(chunk.output_exports, OutputExports::Default) {
        self.canonical_name_for(canonical_ref)
      } else {
        require_binding
      };
      return (
        Expression::new_id_ref_expr(SPAN, namespace, self),
        FinalizedExprProcessHint::empty(),
      );
    }

    // Determine chunk type: Entry (symbol owner is entry module) vs Common
    let is_entry_chunk_for_symbol = chunk.entry_module_idx() == Some(canonical_ref.owner);

    // Get wrap kind for entry chunks
    let wrap_kind = meta.wrap_kind();

    // For CJS-wrapped entry chunks, we access the wrapped module directly via `require_binding`
    // or `require_binding.default` depending on OutputExports.
    // See https://github.com/rolldown/rolldown/blob/16349a4efa8d841d3b5ca8e2ebabf24a1e1c406f/crates/rolldown/src/utils/chunk/render_chunk_exports.rs?plain=1#L159-L182
    if is_entry_chunk_for_symbol && matches!(wrap_kind, WrapKind::Cjs) {
      // Cases #1-3: Entry + Cjs
      let expr = match chunk.output_exports {
        // Case #1: Entry + Cjs + Default + default → require_binding
        OutputExports::Default => Expression::new_id_ref_expr(SPAN, require_binding, self),
        // Cases #2-3: Entry + Cjs + Named → require_binding.default (the wrapped module)
        _ => Expression::new_member_access_expr(require_binding, "default", self),
      };
      return (expr, FinalizedExprProcessHint::FromCjsWrapKindEntry);
    }

    // All other cases: Entry with Esm/None WrapKind, or Common chunks
    // These use the exported name from exports_to_other_chunks
    let exported_name = &self.ctx.chunk_graph.chunk_table[target_chunk_idx].exports_to_other_chunks
      [&canonical_ref][0];
    let is_default_export = exported_name.as_str() == "default";

    // When OutputExports::Default, the entire module.exports IS the default value directly.
    // See https://github.com/rolldown/rolldown/issues/7833
    let expr = match (&chunk.output_exports, is_default_export) {
      // Case #7: Entry + None + Default + default → require_binding
      (OutputExports::Default, true) => Expression::new_id_ref_expr(SPAN, require_binding, self),
      // Cases #5, #8, #10, #12, #14: Named + default → require_binding.default
      // Cases #6, #9, #11, #13, #15: Named + named → require_binding.exportName
      _ => Expression::new_member_expr_or_ident_ref(
        Expression::new_id_ref_expr(SPAN, require_binding, self),
        &[MemberExprProp { name: exported_name.clone(), span: SPAN, optional: false }],
        SPAN,
        self,
      ),
    };

    (expr, FinalizedExprProcessHint::empty())
  }

  fn try_inline_constant_from_namespace_alias(
    &self,
    original_ref: SymbolRef,
    namespace_alias: &NamespaceAlias,
  ) -> Option<(ast::Expression<'ast>, FinalizedExprProcessHint)> {
    let inline_options = self.ctx.options.optimization.inline_const?;
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(original_ref);
    let named_import = self.ctx.module.named_imports.get(&canonical_ref)?;

    if !matches!(&named_import.imported, Specifier::Literal(lit) if lit != "default") {
      return None;
    }

    let import_record = &self.ctx.module.import_records[named_import.record_idx];
    let importee = import_record
      .resolved_module
      .and_then(|module_idx| self.ctx.modules[module_idx].as_normal())?;

    let resolved_export =
      self.ctx.linking_infos[importee.idx].resolved_exports.get(&namespace_alias.property_name)?;

    // Don't inline when there are conflicting CJS sources — the value could differ per branch
    // TODO(hana): Optimize this with conditional inlining
    if resolved_export.cjs_conflicting_symbol_refs.is_some() {
      return None;
    }

    let export_symbol = resolved_export.symbol_ref;
    let canonical_export_ref = self.ctx.symbol_db.canonical_ref_for(export_symbol);

    let constant_meta = self.ctx.constant_value_map.get(&canonical_export_ref)?;

    if matches!(inline_options.mode, InlineConstMode::Smart)
      && (!self.state.contains(TraverseState::SmartInlineConst) || !constant_meta.safe_to_inline)
    {
      return None;
    }
    Some((
      constant_meta.value.to_expression(self.ast_builder.builder()),
      FinalizedExprProcessHint::empty(),
    ))
  }

  /// Try to inline an enum member access from an expression. Handles:
  /// - `Direction.Up` (static member with identifier object)
  /// - `ns.Direction.Up` (chained static member via namespace import)
  /// - `Direction["Up"]` (computed member with string literal key)
  /// - `Direction?.Up` / `Direction?.["Up"]` (optional chain — enum bindings
  ///   are always defined, so `?.` is equivalent to `.`)
  fn try_inline_enum_access(&self, expr: &ast::Expression<'_>) -> Option<ast::Expression<'ast>> {
    let member = expr.get_member_expr()?;
    let (object, property_name) = match member {
      ast::MemberExpression::StaticMemberExpression(m) => (&m.object, m.property.name.as_str()),
      ast::MemberExpression::ComputedMemberExpression(m) => {
        let ast::Expression::StringLiteral(prop) = &m.expression else { return None };
        (&m.object, prop.value.as_str()?)
      }
      ast::MemberExpression::PrivateFieldExpression(_) => return None,
    };
    if let ast::Expression::Identifier(ident) = object {
      return self.try_inline_enum_member(ident, property_name);
    }
    // `ns.Direction.Up` — namespace-import resolution. Only for direct (non-chain)
    // static access; the chained-namespace optional case isn't handled.
    if !matches!(expr, ast::Expression::ChainExpression(_))
      && let ast::MemberExpression::StaticMemberExpression(sm) = member
    {
      return self.try_inline_chained_enum_member(sm);
    }
    None
  }

  /// Try to inline an enum member access like `Direction.Up` → `0`.
  /// Resolves the identifier to its canonical symbol, then looks up the enum member
  /// value in the owning module's `enum_member_value_map`.
  fn try_inline_enum_member(
    &self,
    ident: &ast::IdentifierReference<'_>,
    property_name: &str,
  ) -> Option<ast::Expression<'ast>> {
    let ref_id = ident.reference_id.get()?;
    let symbol_id = self.scope.scoping().get_reference(ref_id).symbol_id()?;
    let symbol_ref: SymbolRef = (self.ctx.idx, symbol_id).into();
    self.try_inline_enum_member_by_ref(symbol_ref, property_name)
  }

  /// Try to inline a chained enum member access like `ns.c.x` → `"c"`.
  /// `ns` is a namespace import (`import * as ns`), `c` is a named export (enum), `x` is the member.
  ///
  /// This is separate from `try_rewrite_member_expr` because `resolved_member_expr_refs` resolves
  /// `ns.c` → identifier `c` with `.x` as a remaining prop. The post-rewrite enum check only
  /// matches `Identifier.property` patterns, so by the time `new_member_expr_or_ident_ref` rebuilds
  /// `c.x`, the inlining window has passed. This method resolves all three levels in one pass.
  fn try_inline_chained_enum_member(
    &self,
    outer_expr: &ast::StaticMemberExpression<'_>,
  ) -> Option<ast::Expression<'ast>> {
    // The object must be a StaticMemberExpression (e.g., `ns.c`)
    let ast::Expression::StaticMemberExpression(inner_expr) = &outer_expr.object else {
      return None;
    };
    // The inner object must be an identifier (e.g., `ns`)
    let ast::Expression::Identifier(ns_ident) = &inner_expr.object else {
      return None;
    };

    // Resolve `ns` to its symbol
    let ref_id = ns_ident.reference_id.get()?;
    let symbol_id = self.scope.scoping().get_reference(ref_id).symbol_id()?;
    let symbol_ref: SymbolRef = (self.ctx.idx, symbol_id).into();
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(symbol_ref);

    // Find which module this namespace belongs to.
    // For `import * as ns from './enums'`, canonical_ref.owner is the importee module.
    let importee = self.ctx.modules[canonical_ref.owner].as_normal()?;

    // Find the exported symbol for the inner property name (e.g., `c`)
    let resolved_export = self.ctx.linking_infos[importee.idx]
      .resolved_exports
      .get(inner_expr.property.name.as_str())?;

    // Don't inline when there are conflicting CJS sources — the value could differ per branch
    if resolved_export.cjs_conflicting_symbol_refs.is_some() {
      return None;
    }

    let canonical_export = self.ctx.symbol_db.canonical_ref_for(resolved_export.symbol_ref);

    // Now try to inline the outer property (e.g., `x`) as an enum member
    self.try_inline_enum_member_by_ref(canonical_export, outer_expr.property.name.as_str())
  }

  fn try_inline_enum_member_by_ref(
    &self,
    symbol_ref: SymbolRef,
    property_name: &str,
  ) -> Option<ast::Expression<'ast>> {
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(symbol_ref);
    let module = self.ctx.modules[canonical_ref.owner].as_normal()?;
    let member_map = module.ecma_view.enum_member_value_map.get(&canonical_ref.symbol)?;
    let meta = member_map.get(property_name)?;
    Some(meta.value.to_expression(self.ast_builder.builder()))
  }

  fn var_declaration_to_expr_seq_and_bindings(
    &self,
    decl: &mut ast::VariableDeclaration<'ast>,
    traverse_state: TraverseState,
  ) -> Option<(Expression<'ast>, Vec<Ident<'ast>>)> {
    let should_hoist = (decl.kind.is_var() && traverse_state.contains(TraverseState::TopLevel))
      || (decl.kind.is_lexical() && traverse_state.contains(TraverseState::IsRootLevel));
    if !should_hoist {
      return None;
    }
    let mut ret = vec![];
    let exprs = decl.declarations.take_in(self).into_iter().filter_map(|var_decl| {
      ret.extend(var_decl.id.get_binding_identifiers().iter().map(|item| item.name));
      // Turn `var ... = ...` to `... = ...`
      let init_expr = var_decl.init?;
      let left = var_decl.id.into_assignment_target(self);
      Some(ast::Expression::new_assignment_expression(
        SPAN,
        ast::AssignmentOperator::Assign,
        left,
        init_expr,
        self,
      ))
    });
    Some((
      ast::Expression::new_sequence_expression(
        SPAN,
        oxc::allocator::Vec::from_iter_in(exprs, self),
        self,
      ),
      ret,
    ))
  }

  fn generate_declaration_of_module_namespace_object(&mut self) -> Vec<ast::Statement<'ast>> {
    if !self.module_namespace_included {
      return vec![];
    }

    let binding_name_for_namespace_object_ref =
      self.canonical_name_for(self.ctx.module.namespace_object_ref);

    // construct `{ prop_name: () => returned, ... }`
    let mut arg_obj_expr = ast::ObjectExpression::dummy(self.allocator());

    let namespace_is_semantically_observed = self
      .ctx
      .linking_info
      .module_namespace_included_reason
      .contains(ModuleNamespaceIncludedReason::Unknown)
      || (self
        .ctx
        .linking_info
        .module_namespace_included_reason
        .contains(ModuleNamespaceIncludedReason::ReExportDynamicExports)
        && self.ctx.linking_info.has_dynamic_exports)
      || self
        .ctx
        .order_wrap_state
        .requires_semantic_namespace(self.ctx.module.namespace_object_ref, |importer_idx| {
          self.ctx.chunk_graph.module_is_in_live_chunk(importer_idx)
        });
    let dynamic_export_names = self
      .ctx
      .linking_info
      .module_namespace_included_reason
      .contains(ModuleNamespaceIncludedReason::SimulateFacadeChunk)
      .then(|| self.ctx.linking_info.dynamically_read_export_names(self.ctx.dynamic_import_usage))
      .flatten();
    let simulated_facade_export_names = (!namespace_is_semantically_observed)
      .then(|| {
        self
          .ctx
          .order_wrap_state
          .simulated_facade_export_names(self.ctx.module.namespace_object_ref)
          .or(dynamic_export_names)
      })
      .flatten();
    // A literal getter without a live binding needs a known read in a partial namespace.
    let inlined_export_names = (self.ctx.linking_info.module_namespace_included_reason
      == ModuleNamespaceIncludedReason::InlinedDynamicImport)
      .then(|| self.ctx.linking_info.dynamically_read_export_names(self.ctx.dynamic_import_usage))
      .flatten();

    // Even if the module namespace is included, some exports may not be used due to `optimize_facade_dynamic_entry_chunks`
    // https://github.com/rolldown/rolldown/blob/d6d65f9080e427cd9feef56eb7a110fbcf6c1414/crates/rolldown/src/stages/generate_stage/chunk_optimizer.rs#L347-L354
    arg_obj_expr.properties.extend(self.ctx.linking_info.canonical_exports(false).filter_map(
      |(export, resolved_export)| {
        // Even if the symbol is not marked as used (generated inside module),
        // it should be included in the namespace export.
        let is_inlinable_constant = self
          .ctx
          .constant_value_map
          .get(&self.ctx.symbol_db.canonical_ref_for(resolved_export.symbol_ref))
          .is_some_and(|meta| !meta.commonjs_export)
          && inlined_export_names.is_none_or(|names| names.contains(export));
        if let Some(export_names) = simulated_facade_export_names {
          if !export_names.contains(export) {
            return None;
          }
        } else if !self.ctx.retained_export_symbols.contains(&resolved_export.symbol_ref)
          && !is_inlinable_constant
        {
          return None;
        }
        // prop_name: () => returned
        let (returned, _) =
          self.finalized_expr_for_symbol_ref(resolved_export.symbol_ref, false, false);
        let key = self.own_data_property_key(export);
        Some(ast::ObjectPropertyKind::new_object_property(
          SPAN,
          key,
          Expression::new_arrow_returning(returned, self),
          false,
          self,
        ))
      },
    ));

    // construct `var [binding_name_for_namespace_object_ref] = __exportAll(...)`
    let decl_stmt = Statement::new_var_decl(
      binding_name_for_namespace_object_ref,
      self.module_namespace_object_expr(arg_obj_expr),
      self,
    );

    let export_all_externals_rec_ids = &self.ctx.linking_info.star_exports_from_external_modules;

    let mut re_export_external_stmts: Option<_> = None;
    if !export_all_externals_rec_ids.is_empty() {
      match self.ctx.options.format {
        OutputFormat::Esm => {
          let re_export_name = self.canonical_name_for_runtime("__reExport");
          let stmts = export_all_externals_rec_ids.iter().copied().flat_map(|idx| {
            let rec = &self.ctx.module.import_records[idx];
            if !self.ctx.linking_info.ns_star_external_re_export_emitted(
              self.ctx.chunk_graph.is_entry_level_star_record(self.ctx.module.idx, idx),
              self.ctx.options.format,
            ) {
              return vec![];
            }
            // importee_exports
            let importee_namespace_name = self.canonical_name_for(rec.namespace_ref);
            let Some(Module::External(module)) =
              rec.resolved_module.and_then(|module_idx| self.ctx.modules.get(module_idx))
            else {
              return vec![];
            };
            self.rendered_external_imports.push(module.idx);
            let importee_name = &module.get_import_path(self.ctx.chunk, self.ctx.resolved_paths);
            // construct `__reExport(importer_exports, importee_exports)`
            let call_expr = CallExpression::new_re_export_call(
              Expression::new_id_ref_expr(SPAN, re_export_name, self),
              Expression::new_id_ref_expr(SPAN, binding_name_for_namespace_object_ref, self),
              Expression::new_id_ref_expr(SPAN, importee_namespace_name, self),
              self,
            );
            // Insert `import * as ns from 'ext'`external module in esm format
            let mut import_stmt =
              Statement::new_import_star_stmt(importee_name, importee_namespace_name, self);
            if let Statement::ImportDeclaration(decl) = &mut import_stmt {
              decl.with_clause = self.new_with_clause(&module.attributes);
            }
            vec![
              import_stmt,
              // Insert `__reExport(foo_exports, ns)`
              ast::Statement::new_expression_statement(
                SPAN,
                Expression::CallExpression(call_expr.into_in(self.allocator())),
                self,
              ),
            ]
          });
          re_export_external_stmts = Some(stmts.collect::<Vec<_>>());
        }
        OutputFormat::Cjs => {
          // A module that loads its externals lazily calls `__reExport` at the position of the
          // `export *` statement, in its init.
          let lazy = self.loads_externals_lazily();
          let stmts = export_all_externals_rec_ids.iter().copied().filter_map(|idx| {
            if lazy {
              return None;
            }
            let rec = &self.ctx.module.import_records[idx];
            let importee_idx = rec.resolved_module?;
            let importee = self.ctx.modules[importee_idx].as_external()?;
            self.rendered_external_imports.push(importee_idx);
            Some(self.cjs_external_re_export_stmt(importee))
          });
          re_export_external_stmts = Some(stmts.collect());
        }
        OutputFormat::Iife | OutputFormat::Umd => {
          let stmts = export_all_externals_rec_ids.iter().copied().filter_map(|idx| {
            let rec = &self.ctx.module.import_records[idx];
            let importee_idx = rec.resolved_module?;
            let importee = self.ctx.modules[importee_idx].as_external()?;
            let canonical_ref = self.ctx.symbol_db.canonical_ref_for(importee.namespace_ref);
            let importee_name =
              self.ctx.chunk.raw_external_ns_names.get(&canonical_ref).map_or_else(
                || self.canonical_name_for(importee.namespace_ref),
                CompactStr::as_str,
              );
            let importee_expr = Expression::new_id_ref_expr(SPAN, importee_name, self);
            Some(self.external_re_export_stmt(importee_expr))
          });
          re_export_external_stmts = Some(stmts.collect());
        }
      }
    }

    if re_export_external_stmts.as_ref().is_some_and(|stmts| !stmts.is_empty()) {
      self.debug_assert_namespace_object_is_open();
    }

    let mut ret = vec![decl_stmt];
    ret.extend(re_export_external_stmts.unwrap_or_default());
    ret.extend(self.generate_declaration_of_deferred_namespace());

    ret
  }

  /// `var x_deferred = __deferNs(() => (init_x(), x_exports), x_exports)`, when tree shaking keeps
  /// the deferred namespace of this module (`import defer`). It comes after the namespace object
  /// that it reads. With dynamic exports (`export *` from CommonJS), the second argument is
  /// absent, and the key list comes from the first evaluation.
  fn generate_declaration_of_deferred_namespace(&self) -> Option<Statement<'ast>> {
    let meta = self.ctx.linking_info;
    let stmt_idx = meta.deferred_namespace_stmt_info?;
    if !meta.stmt_info_included.has_bit(stmt_idx) {
      return None;
    }
    let deferred_name = self.canonical_name_for(meta.deferred_namespace_ref?);
    let namespace_expr =
      || self.finalized_expr_for_symbol_ref(self.ctx.module.namespace_object_ref, false, false).0;
    // The arrow calls `init_x` through its binding: a hoisted `init_x` replaces itself at the
    // first call, and the old function would evaluate the module again. A module without a
    // wrapper (a JSON module) has no visible evaluation.
    let init_body = if self.ctx.order_wrap_state.esm_init_target(self.ctx.idx, meta).is_some() {
      ast::Expression::new_parenthesized_expression(
        SPAN,
        ast::Expression::new_sequence_expression(
          SPAN,
          allocator::Vec::from_array_in(
            [self.deferred_init_call_expr(self.ctx.idx), namespace_expr()],
            self,
          ),
          self,
        ),
        self,
      )
    } else {
      namespace_expr()
    };
    let mut call = CallExpression::new(
      SPAN,
      self.finalized_expr_for_runtime_symbol("__deferNs"),
      None,
      [],
      false,
      self,
    );
    call.pure = true;
    call.arguments.push(Expression::new_arrow_returning(init_body, self).into());
    if !meta.has_dynamic_exports {
      call.arguments.push(namespace_expr().into());
    }
    Some(Statement::new_var_decl(
      deferred_name,
      Expression::CallExpression(call.into_in(self.allocator())),
      self,
    ))
  }

  // Handle `import.meta.xxx`, `import.meta['xxx']`, `import.meta?.xxx` and `import.meta?.['xxx']`
  pub fn try_rewrite_import_meta_prop_expr(
    &mut self,
    member_expr: &ast::MemberExpression<'ast>,
  ) -> Option<Expression<'ast>> {
    if member_expr.object().is_import_meta() {
      let original_expr_span = member_expr.span();
      let can_polyfill_import_meta_url = self.can_polyfill_import_meta_url();

      let name = member_expr.static_property_name()?;
      let Some(property_name) = name.as_str() else {
        // Reference ids are ASCII, so a file URL name with a lone surrogate matches no emitted
        // file. It is reported like any unknown reference id.
        if let Some(file_url) = utils::file_url::strip_file_url_prefix(&name.display().to_string())
        {
          self
            .missing_file_reference_ids
            .entry(CompactStr::new(file_url.reference_id))
            .or_insert(original_expr_span);
        }
        return None;
      };
      match property_name {
        // Try to polyfill `import.meta.url`
        "url" => {
          let new_expr = if can_polyfill_import_meta_url {
            // Replace it with `require('url').pathToFileURL(__filename).href`

            // require('url')
            let require_call = ast::Expression::new_call_expression(
              SPAN,
              ast::Expression::new_identifier(SPAN, "require", self),
              None,
              [ast::Argument::new_string_literal(SPAN, "url", None, self)],
              false,
              self,
            );

            // require('url').pathToFileURL
            let require_path_to_file_url = ast::Expression::new_static_member_expression(
              SPAN,
              require_call,
              ast::IdentifierName::new(SPAN, "pathToFileURL", self),
              false,
              self,
            );

            // require('url').pathToFileURL(__filename)
            let require_path_to_file_url_call = ast::Expression::new_call_expression(
              SPAN,
              require_path_to_file_url,
              None,
              [ast::Argument::new_identifier(SPAN, "__filename", self)],
              false,
              self,
            );

            // require('url').pathToFileURL(__filename).href
            let require_path_to_file_url_href = ast::Expression::new_static_member_expression(
              original_expr_span,
              require_path_to_file_url_call,
              ast::IdentifierName::new(SPAN, "href", self),
              false,
              self,
            );
            Some(require_path_to_file_url_href)
          } else {
            // If we don't support polyfill `import.meta.url` in this platform and format, we just keep it as it is
            // so users may handle it in their own way.
            if !self.ctx.options.format.keep_esm_import_export_syntax() {
              // Claim the span before walking reaches the bare `import.meta`, so the warning knows
              // this is an `import.meta.url`
              self.record_surviving_import_meta(
                member_expr.object().span(),
                EmptyImportMetaKind::Url,
              );
            }
            None
          };
          return new_expr;
        }
        "dirname" | "filename" => {
          let name = oxc::ast::ast::Str::from_str_in(&format!("__{property_name}"), self);
          return can_polyfill_import_meta_url
            .then_some(ast::Expression::new_identifier(SPAN, name, self));
        }
        _ => {}
      }
      return self.rewrite_rolldown_file_url(
        property_name,
        original_expr_span,
        member_expr.node_id(),
      );
    }
    None
  }

  fn can_polyfill_import_meta_url(&self) -> bool {
    matches!(
      (self.ctx.options.platform, &self.ctx.options.format),
      (Platform::Node, OutputFormat::Cjs)
    )
  }

  /// Remember an `import.meta` that no rewrite could get rid of, so it is left to be replaced with
  /// an empty object. Callers are responsible for only reaching this on a non-esm output, which
  /// keeps `import.meta` as-is rather than replacing it.
  pub fn record_surviving_import_meta(&mut self, span: Span, kind: EmptyImportMetaKind) {
    self.surviving_import_meta_spans.entry(span).or_insert(kind);
  }

  fn rewrite_rolldown_file_url(
    &mut self,
    property_name: &str,
    original_expr_span: Span,
    node_id: NodeId,
  ) -> Option<Expression<'ast>> {
    // rewrite `import.meta.ROLLDOWN_FILE_URL_<referenceId>[_<urlId>]`
    if let Some(reference_id) =
      utils::file_url::strip_file_url_prefix(property_name).map(|file_url| file_url.reference_id)
    {
      // A plugin's `resolveFileUrl` result wins over the default. Copy the `&'me`
      // reference out of `ctx` first, so the lookup does not borrow `self` and the
      // error path below can borrow it mutably.
      let resolved_file_urls = self.ctx.resolved_file_urls;
      if let Some(resolved) = resolved_file_urls.get(&(self.ctx.file_idx, self.ctx.idx, node_id)) {
        // The only place this code is parsed. The driver deliberately hands it over
        // unparsed, along with the plugin that produced it.
        match parse_injected_expression(self.allocator(), &resolved.code) {
          Ok(mut expr) => {
            let mut rewriter = SpanRewriter(original_expr_span);
            oxc::ast_visit::VisitJsMut::visit_expression(&mut rewriter, &mut expr);
            return Some(expr);
          }
          Err(diagnostics) => {
            self.resolve_file_url_errors.push((
              resolved.plugin_name.clone(),
              format!(
                "The `resolveFileUrl` hook returned code that is not a valid expression for referenceId={reference_id}: {}
{diagnostics}",
                resolved.code
              ),
            ));
            return None;
          }
        }
      }

      // compute relative path from chunk to asset
      let Ok(asset_file_name) = self.ctx.file_emitter.get_file_name(reference_id) else {
        // Keep the span of the first access, so the diagnostic can point at the source.
        self
          .missing_file_reference_ids
          .entry(CompactStr::new(reference_id))
          .or_insert(original_expr_span);
        return None;
      };
      let output_dir =
        absolutize_path_buf(self.ctx.options.cwd.as_path().join(&self.ctx.options.out_dir));
      let absolute_asset_file_name = asset_file_name.absolutize_with(output_dir);
      let relative_asset_path = &self.ctx.chunk.relative_path_for(&absolute_asset_file_name);

      if !self.ctx.options.format.keep_esm_import_export_syntax()
        && !self.can_polyfill_import_meta_url()
      {
        // Record the origin before walking the generated `import.meta.url`. The generic URL
        // handler reaches the same span later, and first-insert-wins preserves this richer kind.
        self.record_surviving_import_meta(original_expr_span, EmptyImportMetaKind::RolldownFileUrl);
      }

      // new URL({relative_asset_path}, import.meta.url).href
      // TODO: needs import.meta.url polyfill for non esm
      let new_expr = ast::Expression::new_static_member_expression(
        SPAN,
        ast::Expression::new_new_expression(
          SPAN,
          ast::Expression::new_identifier(SPAN, "URL", self),
          None,
          [
            ast::Argument::new_string_literal(
              SPAN,
              oxc::ast::ast::Str::from_str_in(relative_asset_path, self),
              None,
              self,
            ),
            ast::Argument::new_static_member_expression(
              SPAN,
              ast::Expression::new_import_meta(
                // Carry the source span, so that if this generated `import.meta.url` cannot be
                // polyfilled either, the diagnostic points at the `import.meta.ROLLDOWN_FILE_URL_*`
                // the user actually wrote.
                original_expr_span,
                self,
              ),
              ast::IdentifierName::new(SPAN, "url", self),
              false,
              self,
            ),
          ],
          self,
        ),
        ast::IdentifierName::new(SPAN, "href", self),
        false,
        self,
      );
      return Some(new_expr);
    }
    None
  }

  pub fn handle_new_url_with_string_literal_and_import_meta_url(
    &self,
    expr: &mut ast::NewExpression<'ast>,
  ) -> Option<()> {
    let reference = self.ctx.module.new_url_references.get(&expr.node_id())?;
    let file_ref = reference.file_ref.as_ref()?;
    let rec = &self.ctx.module.import_records[reference.import_record_idx];
    let is_callee_global_url = matches!(expr.callee.as_identifier(), Some(ident) if ident.name == "URL" && self.is_global_identifier_reference(ident));

    if !is_callee_global_url {
      return None;
    }

    let is_second_arg_import_meta_url = expr
      .arguments
      .get(1)
      .is_some_and(|arg| arg.as_expression().is_some_and(ExpressionExt::is_import_meta_url));

    if !is_second_arg_import_meta_url {
      return None;
    }

    let first_arg_expr = expr.arguments.first_mut().and_then(|a| a.as_expression_mut())?;
    // bail if not a static string literal
    match &first_arg_expr {
      ast::Expression::StringLiteral(_) => {}
      ast::Expression::TemplateLiteral(tpl) if tpl.is_no_substitution_template() => {}
      _ => return None,
    }

    let filename = self.ctx.file_emitter.get_file_name(file_ref).ok()?;
    let abs_path = self.ctx.options.cwd.join(&self.ctx.options.out_dir).join(filename.as_str());
    let mut import_path = self.ctx.chunk.relative_path_for(abs_path.as_path());
    // Keep the query and fragment, e.g. `sprite.svg#icon`, since they are part of the URL.
    let specifier = rec.module_request.as_str();
    import_path.push_str(&specifier[clean_url(specifier).len()..]);

    self.rewrite_specifier(first_arg_expr, &import_path);
    None
  }

  /// try rewrite `foo_exports.bar` or `foo_exports['bar']`  to `bar` directly
  /// try rewrite `import.meta`
  fn try_rewrite_member_expr(
    &mut self,
    member_expr: &ast::MemberExpression<'ast>,
  ) -> Option<Expression<'ast>> {
    let span = member_expr.span();
    match self.ctx.linking_info.resolved_member_expr_refs.get(&member_expr.node_id()) {
      Some(MemberExprRefResolution {
        resolved: object_ref,
        prop_and_related_span_list: props,
        target_commonjs_exported_symbol: target_commonjs_exported_symbol_meta,
        ..
      }) => object_ref
        .map(|object_ref| {
          let mut inlined_props = 0;
          let object_ref_expr = if let Some((export_ref, _, export_prop_idx)) =
            *target_commonjs_exported_symbol_meta
            && let Some(export_meta) = self.ctx.constant_value_map.get(&export_ref)
          {
            // The props include the exported name, after `default` if the access keeps it
            // (`ns.default.foo`). The constant replaces the object and the props up to the
            // export. A constant is never a function, so a call does not need its receiver.
            inlined_props = export_prop_idx + 1;
            export_meta.value.to_expression(self.ast_builder.builder())
          } else {
            let (object_ref_expr, _) = self.finalized_expr_for_symbol_ref(
              object_ref,
              false,
              target_commonjs_exported_symbol_meta
                .is_some_and(|(_symbol, keeps_default, _)| !keeps_default),
            );
            object_ref_expr
          };
          Expression::new_member_expr_or_ident_ref(
            object_ref_expr,
            &props[inlined_props..],
            span,
            self,
          )
        })
        .or_else(|| Some(Expression::new_member_expr_with_void_zero_object(props, span, self))),
      _ => self.try_rewrite_import_meta_prop_expr(member_expr),
    }
  }

  /// Returns `(original_name, canonical_name)` for keep_names processing.
  /// Returns `Some` only if the name has been deconflicted (renamed).
  fn get_keep_name_info(&self, id: KeepNameId) -> Option<(&'me str, &'me str)> {
    let symbol_ref: SymbolRef = match id {
      KeepNameId::SymbolId(symbol_id) => (self.ctx.idx, symbol_id).into(),
      KeepNameId::ReferenceId(reference_id) => {
        let symbol_id = self.scope.symbol_id_for(reference_id)?;
        (self.ctx.idx, symbol_id).into()
      }
      KeepNameId::CompactStr(_) => {
        return None;
      }
    };

    let original_name = symbol_ref.name(self.ctx.symbol_db);
    let canonical_name = self.canonical_name_for(symbol_ref);
    (original_name != canonical_name).then_some((original_name, canonical_name))
  }

  /// rewrite toplevel `class ClassName {}` to `var ClassName = class {}`
  ///
  /// Takes the class by value so its box can be reused as the class expression;
  /// gives it back unchanged when no transformation applies.
  fn get_transformed_class_decl(
    &mut self,
    mut class: allocator::Box<'ast, ast::Class<'ast>>,
  ) -> Result<ast::Declaration<'ast>, allocator::Box<'ast, ast::Class<'ast>>> {
    let Some(scope_id) = class.scope_id.get() else { return Err(class) };

    if self.scope.scoping().scope_parent_id(scope_id) != Some(self.scope.scoping().root_scope_id())
    {
      return Err(class);
    }

    let Some(id) = class.id.take() else { return Err(class) };

    if let Some(symbol_id) = id.symbol_id.get() {
      if self.ctx.module.self_referenced_class_decl_symbol_ids.contains(&symbol_id) {
        // class T { static a = new T(); }
        // needs to rewrite to `var T = class T { static a = new T(); }`
        let mut id = id.clone();
        let new_name = self.canonical_name_for((self.ctx.idx, symbol_id).into());
        id.name = oxc::ast::ast::Str::from_str_in(new_name, self).into();
        class.id = Some(id);
      }
    }
    // The class box is reused as the initializer, so it must become an expression.
    class.r#type = ast::ClassType::ClassExpression;
    let class_id = class.node_id();
    let declaration = ast::Declaration::new_variable_declaration(
      class.span,
      VariableDeclarationKind::Var,
      [ast::VariableDeclarator::new(
        SPAN,
        ast::BindingPattern::BindingIdentifier(oxc::allocator::Box::new_in(id, self)),
        None,
        Some(Expression::ClassExpression(class)),
        false,
        self,
      )],
      false,
      self,
    );
    self.move_comments(class_id, declaration.node_id());
    Ok(declaration)
  }

  fn move_comments(&mut self, from: NodeId, to: NodeId) {
    if let Some(moves) = &mut self.comment_moves
      && from != NodeId::DUMMY
      && from != to
    {
      moves.insert(from, to);
    }
  }

  fn apply_comment_moves(&self, comments: &[ast::Comment]) {
    let Some(moves) = &self.comment_moves else { return };
    if moves.is_empty() {
      return;
    }
    for comment in comments {
      if comment.is_annotation() && !comment.is_coverage_ignore() {
        continue;
      }
      let Some(owner) = comment.node_id.get() else { continue };
      let Some(mut replacement) = moves.get(&owner).copied() else { continue };
      while let Some(&next) = moves.get(&replacement) {
        replacement = next;
      }
      if replacement != NodeId::ROOT || (comment.is_leading() && !comment.is_annotation()) {
        comment.node_id.set(Some(replacement));
      }
    }
  }

  fn try_rewrite_global_require_call(
    &mut self,
    call_expr: &mut ast::CallExpression<'ast>,
  ) -> Option<Expression<'ast>> {
    if call_expr.is_global_require_call(self.scope) {
      //  `require` calls that can't be recognized by rolldown are ignored in scanning, so they were not stored in `NormalModule#imports`.
      //  we just keep these `require` calls as it is
      if let Some(rec_idx) = self.ctx.module.imports.get(&call_expr.node_id()).copied() {
        let rec = &self.ctx.module.import_records[rec_idx];
        let module_idx = rec.resolved_module?;
        // use `__require` instead of `require`
        if rec.meta.contains(ImportRecordMeta::CallRuntimeRequire) {
          *call_expr.callee.get_inner_expression_mut() = self.finalized_require_expr();
        }
        let rewrite_ast = match &self.ctx.modules[module_idx] {
          Module::Normal(importee) => {
            match importee.module_type {
              ModuleType::Json => {
                // Nodejs treats json files as an esm module with a default export and rolldown follows this behavior.
                // And to make sure the runtime behavior is correct, we need to rewrite `require('xxx.json')` to `require('xxx.json').default` to align with the runtime behavior of nodejs.

                // Rewrite `require(...)` to `require_xxx(...)` or `(init_xxx(), __toCommonJS(xxx_exports).default)`
                let importee_linking_info = &self.ctx.linking_infos[importee.idx];
                let (wrap_ref_expr, hint) = self.finalized_expr_for_symbol_ref(
                  importee_linking_info.wrapper_ref.unwrap(),
                  false,
                  false,
                );
                if matches!(importee.exports_kind, ExportsKind::CommonJs) {
                  if hint.contains(FinalizedExprProcessHint::FromCjsWrapKindEntry) {
                    Some(wrap_ref_expr)
                  } else {
                    Some(ast::Expression::new_call_expression(
                      SPAN,
                      wrap_ref_expr,
                      None,
                      [],
                      false,
                      self,
                    ))
                  }
                } else {
                  let (ns_name, _) =
                    self.finalized_expr_for_symbol_ref(importee.namespace_object_ref, false, false);
                  let to_commonjs_ref_name = self.finalized_expr_for_runtime_symbol("__toCommonJS");
                  Some(Expression::new_seq_in_parens(
                    ast::Expression::new_call_expression(
                      SPAN,
                      wrap_ref_expr,
                      None,
                      [],
                      false,
                      self,
                    ),
                    ast::Expression::new_static_member_expression(
                      SPAN,
                      Expression::new_call_with_arg(to_commonjs_ref_name, ns_name, false, self),
                      ast::IdentifierName::new(SPAN, "default", self),
                      false,
                      self,
                    ),
                    self,
                  ))
                }
              }
              _ => {
                // Rewrite `require(...)` to a wrapper call. Convert used ESM results with
                // `__requireESM` or `__toCommonJS` after initialization.
                let importee_linking_info = &self.ctx.linking_infos[importee.idx];
                // `init_xxx` or `require_xxx`
                let (wrap_ref_expr, hint) = self.finalized_expr_for_symbol_ref(
                  importee_linking_info.wrapper_ref.unwrap(),
                  false,
                  false,
                );

                // `init_xxx()` or `require_xxx()` or `require_xxx`
                let wrap_ref_call_expr =
                  if hint.contains(FinalizedExprProcessHint::FromCjsWrapKindEntry) {
                    wrap_ref_expr
                  } else {
                    ast::Expression::new_call_expression_with_pure(
                      SPAN,
                      wrap_ref_expr,
                      None,
                      [],
                      false,
                      self.ctx.final_esm_init_metadata.init_is_noop(importee.idx),
                      self,
                    )
                  };

                if matches!(importee.exports_kind, ExportsKind::CommonJs)
                  || rec.meta.contains(ImportRecordMeta::IsRequireUnused)
                {
                  // `init_xxx()`
                  Some(wrap_ref_call_expr)
                } else {
                  // `xxx_exports`
                  let (namespace_object_ref_expr, _) =
                    self.finalized_expr_for_symbol_ref(importee.namespace_object_ref, false, false);

                  let is_json_module = rec.meta.contains(ImportRecordMeta::JsonModule);

                  let helper = if rec.meta.contains(ImportRecordMeta::UseCachedEsmRequire) {
                    "__requireESM"
                  } else {
                    "__toCommonJS"
                  };
                  let to_commonjs_call_expr = Expression::new_call_with_arg(
                    self.finalized_expr_for_runtime_symbol(helper),
                    namespace_object_ref_expr,
                    false,
                    self,
                  );

                  let final_expr = if is_json_module {
                    // `__toCommonJS(xxx_exports).default`
                    Expression::new_static_member_expression(
                      SPAN,
                      to_commonjs_call_expr,
                      ast::IdentifierName::new(SPAN, "default", self),
                      false,
                      self,
                    )
                  } else {
                    to_commonjs_call_expr
                  };

                  // `(init_xxx(), __requireESM(xxx_exports))` or `(init_xxx(), __toCommonJS(xxx_exports))`
                  Some(Expression::new_seq_in_parens(wrap_ref_call_expr, final_expr, self))
                }
              }
            }
          }
          Module::External(importee) => {
            self.rendered_external_imports.push(importee.idx);
            let request_path =
              call_expr.arguments.first_mut().expect("require should have an argument");
            // Rewrite `require('xxx')` to `require('fs')`, if there is an alias that maps 'xxx' to 'fs'
            let import_path = importee.get_import_path(self.ctx.chunk, self.ctx.resolved_paths);
            self.rewrite_specifier(request_path.to_expression_mut(), &import_path);
            None
          }
        };
        return rewrite_ast;
      }
    }
    None
  }

  /// Returns `true` when a later `__reExport` can add properties to the namespace object of this
  /// module. Such an object stays open (it accepts new properties), and `__exportAll` gets the
  /// flag `2`. Each other namespace object gets the shape of a native module namespace: it has a
  /// null prototype, and it accepts no new properties.
  ///
  /// A writer is a place in this finalizer that emits a `__reExport` call into a namespace object.
  /// Four writers add properties to the namespace object of a module:
  ///
  /// 1. The writer for an external `export *`, in the namespace declaration.
  /// 2. The writer for the overlay records of strict execution order.
  /// 3. The writer for an ESM importee with dynamic exports.
  /// 4. The writer for a CommonJS importee.
  ///
  /// Each writer calls `debug_assert_namespace_object_is_open` first. Each condition below covers
  /// some of the writers:
  ///
  /// - `has_dynamic_exports` covers writers 3 and 4. They read the current flags, and they emit
  ///   `__reExport` only for an `export *` of a module with dynamic exports. Each pass that gives
  ///   a module dynamic exports also gives dynamic exports to each module that has an `export *`
  ///   of that module. These passes are `determine_has_dynamic_exports` in the link stage and
  ///   `find_entry_level_external_module` in the generate stage.
  /// - `star_exports_from_external_modules` covers writer 1, which reads this list.
  ///   `find_entry_level_external_module` ignores the records in
  ///   `ChunkGraph::entry_level_star_records`. So it can set `has_dynamic_exports` to `false`,
  ///   but writer 1 can still emit `__reExport(ns, <external>)`.
  /// - The overlay condition covers writer 2. Writer 2 reads `reexports_dynamic_exports`, a copy
  ///   that `apply_order_wraps` makes of the `has_dynamic_exports` flag of the importee. Today two
  ///   facts make this condition not necessary:
  ///   - When tree shaking keeps a module, it keeps each `export *` of a module with dynamic
  ///     exports. Writer 2 runs only for an `export *` that tree shaking removes. So writer 2
  ///     never emits `__reExport`.
  ///   - The calls of `find_entry_level_external_module` after `apply_order_wraps` give the same
  ///     flags as the copy. So `has_dynamic_exports` also covers writer 2.
  ///
  ///   The condition uses the same copy as writer 2. So writer 2 never emits `__reExport` into a
  ///   closed object, even if these facts change.
  ///
  /// See internal-docs/runtime-helpers/implementation.md
  fn namespace_object_is_open(&self) -> bool {
    is_namespace_object_open(self.ctx.linking_info, self.ctx.order_wrap_state, self.ctx.idx)
  }

  fn debug_assert_namespace_object_is_open(&self) {
    debug_assert!(
      self.namespace_object_is_open(),
      "`__reExport` writes into the namespace object of `{}`, but that object accepts no new properties",
      self.ctx.module.stable_id
    );
  }

  /// Returns the expression that creates the namespace object of this module from the getters in
  /// `arg_obj_expr`.
  fn module_namespace_object_expr(
    &self,
    arg_obj_expr: ast::ObjectExpression<'ast>,
  ) -> Expression<'ast> {
    let symbols = self.ctx.options.generated_code.symbols;
    let open = self.namespace_object_is_open();
    // An empty namespace without symbols does not call `__exportAll`, because the link stage does
    // not always include `__exportAll` in this case.
    if arg_obj_expr.properties.is_empty() && !symbols {
      return if open {
        self.open_null_prototype_object_expr()
      } else {
        self.frozen_null_prototype_object_expr()
      };
    }
    // The call is `__exportAll({ prop_name: () => returned, ... }, flags)`. With the flag `1`, the
    // object has no `Symbol.toStringTag`. With the flag `2`, the object stays open. When `flags`
    // is `0`, the call has no second argument.
    let flags = u8::from(!symbols) | (u8::from(open) << 1);
    let obj_expr = ast::Argument::ObjectExpression(arg_obj_expr.into_in(self.allocator()));
    let args = if flags == 0 {
      oxc::allocator::Vec::from_iter_in([obj_expr], self)
    } else {
      let flags_expr = ast::Argument::new_numeric_literal(SPAN, f64::from(flags), None, self);
      oxc::allocator::Vec::from_iter_in([obj_expr, flags_expr], self)
    };
    ast::Expression::new_call_expression_with_pure(
      SPAN,
      self.finalized_expr_for_runtime_symbol("__exportAll"),
      None,
      args,
      false,
      true,
      self,
    )
  }

  /// Returns `{ __proto__: null }`, an empty object with a null prototype. V8 keeps the properties
  /// of this object in a hash table (dictionary mode), which is slow to read. Use this object only
  /// when it never gets properties.
  fn null_prototype_object_expr(&self) -> Expression<'ast> {
    ast::Expression::new_object_expression(
      SPAN,
      [ast::ObjectPropertyKind::new_object_property(
        SPAN,
        ast::PropertyKey::new_static_identifier(SPAN, "__proto__", self),
        ast::Expression::new_null_literal(SPAN, self),
        false,
        self,
      )],
      self,
    )
  }

  /// Returns `/* @__PURE__ */ Object.setPrototypeOf({}, null)`, an empty object with a null
  /// prototype. A later `__reExport` adds getters to this object. V8 does not put this object in
  /// dictionary mode, also with these getters, so the getters stay fast to read.
  /// See internal-docs/runtime-helpers/implementation.md
  fn open_null_prototype_object_expr(&self) -> Expression<'ast> {
    let mut call_expr = CallExpression::new(
      SPAN,
      Expression::new_member_access_expr("Object", "setPrototypeOf", self),
      None,
      [],
      false,
      self,
    );
    call_expr.pure = true;
    call_expr.arguments.push(ast::Expression::new_object_expression(SPAN, [], self).into());
    call_expr.arguments.push(ast::Expression::new_null_literal(SPAN, self).into());
    Expression::CallExpression(call_expr.into_in(self.allocator()))
  }

  /// Returns `/* @__PURE__ */ Object.freeze({ __proto__: null })`. This expression creates an
  /// empty namespace object with the shape of a native one, but with no `Symbol.toStringTag`.
  fn frozen_null_prototype_object_expr(&self) -> Expression<'ast> {
    Expression::new_call_with_arg(
      Expression::new_member_access_expr("Object", "freeze", self),
      self.null_prototype_object_expr(),
      true,
      self,
    )
  }

  /// `/* @__PURE__ */ Object.freeze(Object.defineProperty({ __proto__: null, default: <expr> }, Symbol.toStringTag, { value: "Module" }))`
  /// (or `/* @__PURE__ */ Object.freeze({ __proto__: null, default: <expr> })` when
  /// `generatedCode.symbols` is `false`).
  ///
  /// The namespace a CJS `import()` resolves to when the importee chunk is rendered in
  /// `OutputExports::Default` mode, so `require()` hands back the default export itself.
  fn default_only_namespace_expr(&self, default_expr: Expression<'ast>) -> Expression<'ast> {
    let new_property = |name: &'static str, value: Expression<'ast>| {
      ast::ObjectPropertyKind::new_object_property(
        SPAN,
        ast::PropertyKey::new_static_identifier(SPAN, name, self),
        value,
        false,
        self,
      )
    };
    let mut namespace_expr = ast::Expression::new_object_expression(
      SPAN,
      [
        new_property("__proto__", ast::Expression::new_null_literal(SPAN, self)),
        new_property("default", default_expr),
      ],
      self,
    );
    if self.ctx.options.generated_code.symbols {
      let descriptor = ast::Expression::new_object_expression(
        SPAN,
        [new_property(
          "value",
          ast::Expression::new_string_literal(
            SPAN,
            oxc::ast::ast::Str::from_str_in("Module", self),
            None,
            self,
          ),
        )],
        self,
      );
      namespace_expr = ast::Expression::new_call_expression(
        SPAN,
        Expression::new_member_access_expr("Object", "defineProperty", self),
        None,
        [
          ast::Argument::from(namespace_expr),
          ast::Argument::from(Expression::new_member_access_expr("Symbol", "toStringTag", self)),
          ast::Argument::from(descriptor),
        ],
        false,
        self,
      );
    }
    Expression::new_call_with_arg(
      Expression::new_member_access_expr("Object", "freeze", self),
      namespace_expr,
      true,
      self,
    )
  }

  fn try_rewrite_inline_dynamic_import_expr(
    &self,
    import_expr: &oxc::allocator::Box<'ast, ImportExpression<'ast>>,
  ) -> Option<Expression<'ast>> {
    let rec_idx = self.ctx.module.imports.get(&import_expr.node_id())?;
    let rec = &self.ctx.module.import_records[*rec_idx];
    let importee_id = rec.resolved_module?;

    // Inlining a lazy boundary would pull the module it stands for into the bundle eagerly.
    // Leave it for `try_rewrite_import_expression`, which emits the `requestLazy` call.
    if self.ctx.options.is_dev_mode_enabled()
      && let Module::Normal(importee) = &self.ctx.modules[importee_id]
      && is_lazy_proxy(&importee.id)
    {
      return None;
    }

    if rec.meta.contains(ImportRecordMeta::DeadDynamicImport) {
      // `Promise.resolve().then(() => /* @__PURE__ */ Object.freeze({ __proto__: null }))`
      return Some(Expression::new_promise_resolve_then(
        self.frozen_null_prototype_object_expr(),
        self,
      ));
    }

    if self.ctx.options.code_splitting.is_disabled() {
      if rec.is_defer_phase()
        && self.ctx.linking_infos[importee_id].dynamic_defer_target
        && let Some(new_expr) = self.rewrite_dynamic_import_of_defer_target(None, importee_id, true)
      {
        return Some(new_expr);
      }
      match &self.ctx.modules[importee_id] {
        Module::Normal(importee) => {
          let importee_linking_info = &self.ctx.linking_infos[importee_id];
          let new_expr = match importee_linking_info.wrap_kind() {
            WrapKind::Esm => {
              let importee_linking_info = &self.ctx.linking_infos[importee_id];

              // `init_foo`
              let importee_wrapper_ref_name =
                self.canonical_name_for(importee_linking_info.wrapper_ref.unwrap());

              // `foo_exports`
              let importee_namespace_name = self.canonical_name_for(importee.namespace_object_ref);

              if importee_linking_info.is_tla_or_contains_tla_dependency {
                let callee = Expression::new_id_ref_expr(SPAN, importee_wrapper_ref_name, self);
                let init = if importee_linking_info.uses_esm_async {
                  // Observe the cycle's result without adding a static dependency.
                  Expression::new_call_with_arg(
                    callee,
                    Expression::new_boolean_literal(SPAN, true, self),
                    false,
                    self,
                  )
                } else if importee_linking_info.import_defer_tracked_deps.is_none() {
                  // Defer evaluation of the wrapper to a promise job, as with native `import()`.
                  Expression::new_promise_resolve_then(
                    Expression::new_call_expression(SPAN, callee, None, [], false, self),
                    self,
                  )
                } else {
                  Expression::new_call_expression(SPAN, callee, None, [], false, self)
                };
                Some(Expression::new_callee_then_call(
                  init,
                  Expression::new_id_ref_expr(SPAN, importee_namespace_name, self),
                  self,
                ))
              } else {
                //  Promise.resolve().then(function() { return (init_foo(), foo_exports) })
                Some(Expression::new_promise_resolve_then(
                  Expression::new_seq_in_parens(
                    ast::Expression::new_call_expression(
                      SPAN,
                      Expression::new_id_ref_expr(SPAN, importee_wrapper_ref_name, self),
                      None,
                      [],
                      false,
                      self,
                    ),
                    Expression::new_id_ref_expr(SPAN, importee_namespace_name, self),
                    self,
                  ),
                  self,
                ))
              }
            }
            WrapKind::Cjs => {
              //  `__toESM(require_foo())`
              let to_esm_fn_name = self.canonical_name_for_runtime("__toESM");
              let importee_wrapper_ref_name =
                self.canonical_name_for(importee_linking_info.wrapper_ref.unwrap());
              Some(Expression::new_promise_resolve_then(
                Expression::new_to_esm_wrapper(
                  Expression::new_id_ref_expr(SPAN, to_esm_fn_name, self),
                  ast::Expression::new_call_expression(
                    SPAN,
                    Expression::new_id_ref_expr(SPAN, importee_wrapper_ref_name, self),
                    None,
                    [],
                    false,
                    self,
                  ),
                  self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
                  self,
                ),
                self,
              ))
            }
            WrapKind::None => {
              // The nature of `import()` is to load the module dynamically/lazily, so imported modules would
              // must be wrapped, so we could make sure the module is executed lazily.
              if cfg!(debug_assertions) {
                unreachable!()
              }
              None
            }
          };
          return new_expr;
        }
        Module::External(_) => {
          // iife format doesn't support external module
        }
      }
    }
    None
  }

  /// Returns whether any part of this statement survives tree shaking.
  fn retain_included_declarators(
    &self,
    stmt: &mut Statement<'ast>,
    mut range: std::ops::Range<usize>,
  ) -> bool {
    let included = |idx| {
      self.ctx.linking_info.stmt_info_included.has_bit(idx)
        || self.ctx.order_wrap_state.forces_runtime_stmt(
          self.ctx.runtime,
          self.ctx.idx,
          &self.ctx.stmt_infos[idx],
        )
    };
    if range.len() == 1 {
      return included(StmtInfoIdx::new(range.start));
    }
    let declaration = match stmt {
      Statement::ExportDeclaration(export) => &mut export.declaration,
      stmt => stmt.to_declaration_mut(),
    };
    let ast::Declaration::VariableDeclaration(decl) = declaration else {
      unreachable!("only variable declarations have multiple statement infos");
    };
    debug_assert_eq!(decl.declarations.len(), range.len());
    decl.declarations.retain(|_| included(StmtInfoIdx::new(range.next().unwrap())));
    !decl.declarations.is_empty()
  }

  #[expect(clippy::too_many_lines)]
  fn remove_unused_top_level_stmt(&mut self, program: &mut ast::Program<'ast>) -> usize {
    let mut last_import_stmt_idx = None;
    // The preprocessor puts all static requests first. An excluded re-export can still
    // emit an initializer, so count the actual output prefix for a tracked async body.
    let tracked_tla = self.ctx.module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait)
      && self.ctx.linking_info.import_defer_tracked_deps.is_some();
    let mut user_body_start = None;
    let warns_dropped_import_attributes =
      self.ctx.options.checks.contains(EventKindSwitcher::DroppedImportAttribute)
        && !self.ctx.options.format.keep_esm_import_export_syntax();

    let mut legal_comments =
      program.comments.iter().filter(|comment| comment.is_legal()).peekable();
    let mut legal_comment_owner = Some(NodeId::ROOT);

    let old_body = program.body.take_in(self);
    old_body.into_iter().zip(self.ctx.stmt_infos.source_ranges()).for_each(
      |(mut top_stmt, range)| {
        let stmt_info_idx = StmtInfoIdx::new(range.start);
        if tracked_tla && user_body_start.is_none() && !top_stmt.is_module_declaration_with_source()
        {
          user_body_start = Some(program.body.len());
        }
        // Runs for excluded statements too. An `export *` from an external is excluded, but its
        // `require()` is still rendered.
        if warns_dropped_import_attributes
          && let Some(decl) = top_stmt.as_module_declaration()
          && let Some(with_clause) = decl.with_clause()
        {
          let rec_idx = self.ctx.module.imports[&decl.node_id()];
          let importee = self.ctx.module.import_records[rec_idx]
            .resolved_module
            .and_then(|idx| self.ctx.modules[idx].as_external());
          // `require()` loads JSON without the attribute.
          if importee.is_some_and(|importee| {
            !importee.attributes.is_empty() && !importee.attributes.iter().eq([("type", "json")])
          }) {
            self.dropped_import_attributes.push((rec_idx, with_clause.span));
          }
        }

        if !self.retain_included_declarators(&mut top_stmt, range) {
          // For ESM-wrapped modules, excluded re-export statements still need init calls for
          // correct initialization order. Their targets are precomputed by the generate
          // stage's `Sealed<FinalEsmInitMetadata>`; emitting the calls (with the module-wide dedup
          // below) is all that happens here.
          if let Some(targets) = self
            .ctx
            .final_esm_init_metadata
            .transitive_init_targets(self.ctx.idx)
            .and_then(|targets_by_stmt| targets_by_stmt.get(&stmt_info_idx))
          {
            for &target in targets {
              let init_expr = match target {
                WrappedEsmInitTarget::Module(importee_idx) => {
                  if !self.generated_init_esm_importee_ids.insert(importee_idx)
                    || self.is_lazy_host_init_moved(importee_idx)
                  {
                    continue;
                  }
                  if self.is_deferred_group_member(importee_idx) {
                    self.record_group_member(importee_idx);
                    continue;
                  }
                  // An excluded re-export can forward to a TLA-tainted wrapper. The current
                  // module is then TLA-tainted as well, so its async init body must await the
                  // forwarded promise before later statements observe the importee's bindings.
                  let init_expr = self.import_stmt_init_expr(importee_idx, SPAN);
                  self.record_group_init_call(importee_idx, &init_expr);
                  init_expr
                }
                WrappedEsmInitTarget::CjsCarrier(key) => {
                  if !self.generated_order_cjs_carriers.insert(key) {
                    continue;
                  }
                  self.order_cjs_carrier_init_call_expr(key, SPAN)
                }
                WrappedEsmInitTarget::SharedDeferredEagerInit(importee_idx) => {
                  if !self.generated_init_esm_importee_ids.insert(importee_idx) {
                    continue;
                  }
                  let init_expr = self.shared_deferred_eager_init_call_expr(importee_idx, SPAN);
                  self.record_group_call(&init_expr);
                  init_expr
                }
              };
              let init_stmt = ast::Statement::new_expression_statement(SPAN, init_expr, self);
              self.push_init_stmt(&mut program.body, init_stmt);
            }
          }
          let overlay_records = self
            .ctx
            .order_wrap_state
            .import_overlays_for_statement(self.ctx.idx, stmt_info_idx)
            .map(|(key, overlay)| {
              (
                key.record,
                overlay.reexports_dynamic_exports,
                !overlay.retained_reexport_path.is_empty(),
              )
            })
            .collect::<Vec<_>>();
          for (rec_idx, reexports_dynamic_exports, has_retained_reexport_path) in overlay_records {
            if !has_retained_reexport_path
              && let Some(init_stmt) = self.wrapped_esm_init_stmt_for_import_record(rec_idx)
            {
              self.push_init_stmt(&mut program.body, init_stmt);
            }
            if !reexports_dynamic_exports {
              continue;
            }
            let Some(importee_idx) = self.ctx.module.import_records[rec_idx].resolved_module else {
              continue;
            };
            let Some(importee) = self.ctx.modules[importee_idx].as_normal() else {
              continue;
            };
            self.debug_assert_namespace_object_is_open();
            let (importer_namespace_ref, _) = self.finalized_expr_for_symbol_ref(
              self.ctx.module.namespace_object_ref,
              false,
              false,
            );
            let (importee_namespace_ref, _) =
              self.finalized_expr_for_symbol_ref(importee.namespace_object_ref, false, false);
            let call_expr = CallExpression::new_re_export_call(
              self.finalized_expr_for_runtime_symbol("__reExport"),
              importer_namespace_ref,
              importee_namespace_ref,
              self,
            );
            program.body.push(ast::Statement::new_expression_statement(
              top_stmt.span(),
              Expression::CallExpression(call_expr.into_in(self.allocator())),
              self,
            ));
          }
          return;
        }

        let is_module_decl = top_stmt.is_module_declaration_with_source();
        if !is_module_decl {
          // Legal comments of the removed statements before this one move here, or to the file
          // header if this is the first one. See internal-docs/ast-mutation/implementation.md.
          let id = top_stmt.node_id();
          let span = top_stmt.span();
          let owner = legal_comment_owner.take().unwrap_or(id);
          while let Some(comment) = legal_comments.next_if(|it| it.span.start < span.end) {
            if comment.span.start < span.start && comment.node_id.get() != Some(id) {
              comment.node_id.set(Some(owner));
            }
          }
        }

        if let Some(import_decl) = top_stmt.as_import_declaration() {
          let import_id = import_decl.node_id();
          let rec_idx = self.ctx.module.imports[&import_id];
          if self.transform_or_remove_import_export_stmt(&mut top_stmt, rec_idx) {
            self.move_comments(import_id, NodeId::ROOT);
            return;
          }
        } else if let Some(export_all_decl) = top_stmt.as_export_all_declaration() {
          let rec_idx = self.ctx.module.imports[&export_all_decl.node_id()];
          if export_all_decl.exported.is_some()
            || self.ctx.module.import_records[rec_idx]
              .meta
              .contains(ImportRecordMeta::CjsStarNamedExports)
          {
            if self.transform_or_remove_import_export_stmt(&mut top_stmt, rec_idx) {
              return;
            }
          } else {
            if self.ctx.order_wrap_state.is_consumer_local_reexport_route(self.ctx.idx) {
              return;
            }
            let rec = &self.ctx.module.import_records[rec_idx];
            let Some(module_idx) = rec.resolved_module else { return };
            match &self.ctx.modules[module_idx] {
              Module::Normal(importee) => {
                let importee_linking_info = &self.ctx.linking_infos[importee.idx];
                // Same shared obligation gate as the import-declaration path; the statement is
                // included by construction here.
                let consumer_local_route =
                  self.ctx.order_wrap_state.is_consumer_local_reexport_route(importee.idx);
                if record_is_init_obligation(
                  ObligationPurpose::Emit,
                  self.ctx.order_wrap_state,
                  self.ctx.module,
                  rec,
                  rec_idx,
                  true,
                ) && (matches!(importee_linking_info.wrap_kind(), WrapKind::None)
                  || consumer_local_route)
                  && let Some(init_stmt) = self.wrapped_esm_init_stmt_for_import_record(rec_idx)
                {
                  self.push_init_stmt(&mut program.body, init_stmt);
                }

                if matches!(importee_linking_info.wrap_kind(), WrapKind::Esm)
                  && !consumer_local_route
                {
                  // The body of a member of a deferred group runs in the wrapper of the root.
                  if self.is_deferred_group_member(importee.idx) {
                    self.record_group_member(importee.idx);
                  } else {
                    // Recorded so the entry prelude does not call it again ahead of this statement.
                    self.generated_init_esm_importee_ids.insert(importee.idx);
                    if !self.is_lazy_host_init_moved(importee.idx) {
                      let init_expr = self.import_stmt_init_expr(importee.idx, SPAN);
                      self.record_group_init_call(importee.idx, &init_expr);
                      let init_stmt =
                        ast::Statement::new_expression_statement(SPAN, init_expr, self);
                      self.push_init_stmt(&mut program.body, init_stmt);
                    }
                  }
                }

                match importee.exports_kind {
                  ExportsKind::Esm => {
                    if importee_linking_info.has_dynamic_exports {
                      self.debug_assert_namespace_object_is_open();
                      // exports
                      let (importer_namespace_ref, _) = self.finalized_expr_for_symbol_ref(
                        self.ctx.module.namespace_object_ref,
                        false,
                        false,
                      );
                      // otherExports
                      let (importee_namespace_ref, _) = self.finalized_expr_for_symbol_ref(
                        importee.namespace_object_ref,
                        false,
                        false,
                      );

                      let call_expr = CallExpression::new_re_export_call(
                        self.finalized_expr_for_runtime_symbol("__reExport"),
                        importer_namespace_ref,
                        importee_namespace_ref,
                        self,
                      );
                      let call_expr =
                        Expression::CallExpression(call_expr.into_in(self.allocator()));
                      // __reExport(exports, otherExports)
                      let stmt = ast::Statement::new_expression_statement(SPAN, call_expr, self);
                      if let Some(event_idx) = self.record_group_init() {
                        self.group_init_stmts.push((event_idx, program.body.len()));
                      }
                      self.push_init_stmt(&mut program.body, stmt);
                    }
                  }
                  ExportsKind::CommonJs => {
                    // If **commonjs** treeshake is enabled, the module_namespace is included on
                    // demand, we should skip generate related `__reExport` statements
                    // See: https://github.com/rolldown/rolldown/blob/60fc81ada3955ce84b38a5edbb33a169d1f89f15/crates/rolldown/src/stages/link_stage/reference_needed_symbols.rs?plain=1#L148-L150
                    if !self.module_namespace_included {
                      // No name is used, but side effects must still run: `require_foo()`
                      if importee.side_effects.has_side_effects() {
                        let (importee_wrapper_ref_expr, hint) = self.finalized_expr_for_symbol_ref(
                          importee_linking_info.wrapper_ref.unwrap(),
                          false,
                          false,
                        );
                        // For a CJS entry in another chunk, the expression is already its
                        // `module.exports`, not the `require_foo` wrapper, so do not call it
                        let require_expr =
                          if hint.contains(FinalizedExprProcessHint::FromCjsWrapKindEntry) {
                            importee_wrapper_ref_expr
                          } else {
                            ast::Expression::new_call_expression(
                              SPAN,
                              importee_wrapper_ref_expr,
                              None,
                              [],
                              false,
                              self,
                            )
                          };
                        let stmt =
                          ast::Statement::new_expression_statement(SPAN, require_expr, self);
                        if !self.transfer_import_stmt(rec_idx, &stmt) {
                          self.push_init_stmt(&mut program.body, stmt);
                        }
                      }
                      return;
                    }
                    self.debug_assert_namespace_object_is_open();

                    let re_export_fn_name = self.finalized_expr_for_runtime_symbol("__reExport");

                    // importer_exports
                    let (importer_namespace_ref, _) = self.finalized_expr_for_symbol_ref(
                      self.ctx.module.namespace_object_ref,
                      false,
                      false,
                    );

                    // __toESM
                    let to_esm_fn_ref = self.finalized_expr_for_runtime_symbol("__toESM");

                    // require_foo
                    let (importee_wrapper_ref_expr, _) = self.finalized_expr_for_symbol_ref(
                      importee_linking_info.wrapper_ref.unwrap(),
                      false,
                      false,
                    );

                    let call_expr = CallExpression::new_re_export_call(
                      re_export_fn_name,
                      importer_namespace_ref,
                      Expression::new_to_esm_wrapper(
                        to_esm_fn_ref,
                        ast::Expression::new_call_expression(
                          SPAN,
                          importee_wrapper_ref_expr,
                          None,
                          [],
                          false,
                          self,
                        ),
                        self.ctx.module.should_consider_node_esm_spec_for_static_import(),
                        self,
                      ),
                      self,
                    );

                    // __reExport(importer_exports, __toESM(require_foo()))
                    let stmt = ast::Statement::new_expression_statement(
                      SPAN,
                      Expression::CallExpression(call_expr.into_in(self.allocator())),
                      self,
                    );
                    if let Some(event_idx) = self.record_group_init() {
                      self.group_init_stmts.push((event_idx, program.body.len()));
                    }
                    self.push_init_stmt(&mut program.body, stmt);
                  }
                  ExportsKind::None => {}
                }
              }
              Module::External(external) => {
                // A module of a deferred closure in CommonJS output loads the external here, in
                // its init: `__reExport(x_exports, require("ext"))`. Other modules get the call
                // with the namespace declaration, and the statement is removed.
                if self.loads_externals_lazily() {
                  self.debug_assert_namespace_object_is_open();
                  program.body.push(self.cjs_external_re_export_stmt(external));
                }
                return;
              }
            }

            return;
          }
        } else if let ast::Statement::ExportDefaultDeclaration(default_decl) = top_stmt {
          use ast::ExportDefaultDeclarationKind;
          let export_id = default_decl.node_id();
          let default_decl_span = default_decl.span;
          match default_decl.unbox().declaration {
            // Special case: when exporting an identifier that's already the default export symbol
            ast::ExportDefaultDeclarationKind::Identifier(id)
              if self.scope.scoping().get_reference(id.reference_id()).symbol_id().is_some_and(
                |symbol_id| symbol_id == self.ctx.module.default_export_ref.symbol,
              ) =>
            {
              // "let a = ..;export default a" => "let a = ..;" (no transformation needed)
              return;
            }
            decl @ ast::match_expression!(ExportDefaultDeclarationKind) => {
              let mut init_expr = decl.into_expression();
              let canonical_name_for_default_export_ref =
                self.canonical_name_for(self.ctx.module.default_export_ref);

              // Check if we need to add __name() helper for anonymous function/class expressions or arrow functions
              if self.ctx.options.keep_names {
                let only_default = matches!(
                  init_expr.without_parentheses(),
                  ast::Expression::ClassExpression(class_expression)
                    if Self::class_body_has_unknown_static_key(&class_expression.body)
                );
                let inner_expr = init_expr.without_parentheses_mut();
                let needs_inline_name = match inner_expr {
                  ast::Expression::FunctionExpression(func) if func.id.is_none() => true,
                  ast::Expression::ClassExpression(class_expression)
                    if class_expression.id.is_none() =>
                  {
                    let default_name = CompactStr::from("default");
                    if let Some(element) = self.keep_name_helper_for_class(
                      Some(KeepNameId::CompactStr(&default_name)),
                      &class_expression.body,
                    ) {
                      class_expression.body.body.insert(0, element);
                      false
                    } else {
                      self
                        .keep_name_for_class(
                          Some(KeepNameId::CompactStr(&default_name)),
                          &class_expression.body,
                        )
                        .is_some()
                    }
                  }
                  ast::Expression::ArrowFunctionExpression(_) => true,
                  _ => false,
                };

                if needs_inline_name {
                  // Wrap the expression inline: `__name(<expr>, "default")`
                  // This matches esbuild's output and allows tree-shaking with PURE annotation
                  let name_ref = self.canonical_ref_for_runtime("__name");
                  let (finalized_callee, _) =
                    self.finalized_expr_for_symbol_ref(name_ref, false, false);
                  init_expr = Expression::new_keep_name_call(
                    "default",
                    init_expr,
                    finalized_callee,
                    true, // pure annotation for tree-shaking
                    only_default,
                    self,
                  );
                }
              }

              top_stmt =
                Statement::new_var_decl(canonical_name_for_default_export_ref, init_expr, self);
            }
            ast::ExportDefaultDeclarationKind::FunctionDeclaration(mut func) => {
              // "export default function() {}" => "function default() {}"
              // "export default function foo() {}" => "function foo() {}"
              if func.id.is_none() {
                let canonical_name_for_default_export_ref =
                  self.canonical_name_for(self.ctx.module.default_export_ref);
                func.id = Some(BindingIdentifier::new_id(
                  SPAN,
                  canonical_name_for_default_export_ref,
                  self,
                ));

                // When keep_names is enabled, preserve "default" as the function name
                if self.ctx.options.keep_names && self.can_hoist_keep_names() {
                  let new_name = canonical_name_for_default_export_ref.into();
                  self.hoisted_keep_names.push(("default".into(), new_name));
                } else if self.ctx.options.keep_names {
                  // current statement will be pushed to program.body, so the insert position is program.body.len() + 1
                  let insert_position = program.body.len() + 1;
                  self.keep_name_statement_to_insert.push((
                    insert_position,
                    CompactStr::new("default"),
                    CompactStr::new(canonical_name_for_default_export_ref),
                    false,
                  ));
                }
              }
              top_stmt = ast::Statement::FunctionDeclaration(func);
            }
            ast::ExportDefaultDeclarationKind::ClassDeclaration(mut class) => {
              // "export default class {}" => "class default {}"
              // "export default class Foo {}" => "class Foo {}"
              let mut keep_name_call = None;
              if class.id.is_none() {
                let canonical_name_for_default_export_ref =
                  self.canonical_name_for(self.ctx.module.default_export_ref);

                // When keep_names is enabled, preserve "default" as the class name
                // Skip if class has static name property
                if self.ctx.options.keep_names {
                  let default_name = CompactStr::from("default");
                  if let Some(element) = self.keep_name_helper_for_class(
                    Some(KeepNameId::CompactStr(&default_name)),
                    &class.body,
                  ) {
                    class.body.body.insert(0, element);
                  } else if self
                    .keep_name_for_class(Some(KeepNameId::CompactStr(&default_name)), &class.body)
                    .is_some()
                  {
                    keep_name_call = Some(canonical_name_for_default_export_ref);
                  }
                }

                if keep_name_call.is_none() {
                  class.id = Some(BindingIdentifier::new_id(
                    SPAN,
                    canonical_name_for_default_export_ref,
                    self,
                  ));
                }
              }

              class.span = default_decl_span;
              if let Some(canonical_name_for_default_export_ref) = keep_name_call {
                // Neither class static blocks nor class fields in the target:
                // `var default = __name(class {}, "default")`
                let name_ref = self.canonical_ref_for_runtime("__name");
                let (finalized_callee, _) =
                  self.finalized_expr_for_symbol_ref(name_ref, false, false);
                class.r#type = ast::ClassType::ClassExpression;
                let only_default = Self::class_body_has_unknown_static_key(&class.body);
                let init_expr = Expression::new_keep_name_call(
                  "default",
                  Expression::ClassExpression(class),
                  finalized_callee,
                  true,
                  only_default,
                  self,
                );
                top_stmt =
                  Statement::new_var_decl(canonical_name_for_default_export_ref, init_expr, self);
              } else {
                // Class should be handled specially, because the `ClassDecl` will be transformed again.
                top_stmt = ast::Statement::ClassDeclaration(class);
              }
            }
            ast::ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => {
              unreachable!("TypeScript declarations are stripped before the finalizer runs")
            }
          }

          self.move_comments(export_id, top_stmt.node_id());
          *top_stmt.span_mut() = default_decl_span;
        } else if let ast::Statement::ExportDeclaration(export_decl) = top_stmt {
          // `export var foo = 1` => `var foo = 1`
          // `export function foo() {}` => `function foo() {}`
          // `export class Foo {}` => `class Foo {}`
          let export_id = export_decl.node_id();
          let export_decl_span = export_decl.span;
          let mut decl = export_decl.unbox().declaration;
          self.move_comments(export_id, decl.node_id());
          *decl.span_mut() = export_decl_span;
          top_stmt = ast::Statement::from(decl);
        } else if matches!(top_stmt, ast::Statement::ExportNamedDeclaration(_)) {
          // `export { foo }`
          // Remove this statement by ignoring it
          return;
        } else if let Some(export_from_decl) = top_stmt.as_export_from_declaration_mut() {
          // `export { foo } from 'path'`
          let rec_idx = self.ctx.module.imports[&export_from_decl.node_id()];
          if self.transform_or_remove_import_export_stmt(&mut top_stmt, rec_idx) {
            return;
          }
        }

        if self.ctx.options.top_level_var {
          if let Statement::VariableDeclaration(var_decl) = &mut top_stmt {
            if matches!(
              var_decl.kind,
              ast::VariableDeclarationKind::Let | ast::VariableDeclarationKind::Const
            ) {
              var_decl.kind = ast::VariableDeclarationKind::Var;
            }
          }
          if let Statement::ClassDeclaration(class_decl) = top_stmt {
            top_stmt = match self.get_transformed_class_decl(class_decl) {
              Ok(decl) => Statement::from(decl),
              Err(class_decl) => Statement::ClassDeclaration(class_decl),
            };
          }
        }
        if let Some(event_idx) = self.pending_group_init.take() {
          self.group_init_stmts.push((event_idx, program.body.len()));
        }
        program.body.push(top_stmt);
        if is_module_decl {
          last_import_stmt_idx = Some(program.body.len());
        }
      },
    );
    debug_assert!(self.pending_group_init.is_none(), "a group statement did not reach the body");
    let mut last_import_stmt_idx = if tracked_tla {
      user_body_start.unwrap_or(program.body.len())
    } else {
      last_import_stmt_idx.unwrap_or(0)
    };
    self.move_group_init_stmts(program, &mut last_import_stmt_idx);
    last_import_stmt_idx
  }

  fn process_fn(
    &self,
    symbol_binding_id: Option<KeepNameId>,
    name_binding_id: Option<KeepNameId>,
  ) -> Option<(usize, CompactStr, CompactStr)> {
    if !self.ctx.options.keep_names {
      return None;
    }
    let (original_name, _) = self.get_keep_name_info(name_binding_id?)?;
    let (_, canonical_name) = self.get_keep_name_info(symbol_binding_id?)?;
    let original_name: CompactStr = CompactStr::new(original_name);
    let new_name = CompactStr::new(canonical_name);
    let insert_position = self.cur_stmt_index + 1;
    Some((insert_position, original_name, new_name))
  }

  fn process_keep_name_for_expression(
    &self,
    keep_name_id: Option<KeepNameId>,
    expr: &mut ast::Expression<'ast>,
  ) {
    // Don't rewrite `__name` runtime helper itself.
    if !self.ctx.options.keep_names || self.ctx.runtime.id() == self.ctx.idx {
      return;
    }

    match expr {
      ast::Expression::ClassExpression(class_expression) => {
        // Named class expressions are handled in visit_expression
        if class_expression.id.is_some() {
          return;
        }
        if let Some(element) = self.keep_name_helper_for_class(keep_name_id, &class_expression.body)
        {
          class_expression.body.body.insert(0, element);
        } else if !self.can_keep_class_name_in_class_body() {
          self.wrap_class_expr_with_keep_name(keep_name_id, expr);
        }
      }
      ast::Expression::FunctionExpression(fn_expression) => {
        // Named function expressions are handled in visit_expression
        if fn_expression.id.is_some() {
          return;
        }
        if let Some((_insert_position, original_name, _)) =
          self.process_fn(keep_name_id, keep_name_id)
        {
          let name_ref = self.canonical_ref_for_runtime("__name");
          let (finalized_callee, _) = self.finalized_expr_for_symbol_ref(name_ref, false, false);
          expr.replace_with(|fn_expr| {
            Expression::new_keep_name_call(
              &original_name,
              fn_expr,
              finalized_callee,
              true,
              false,
              self,
            )
          });
        }
      }
      ast::Expression::ArrowFunctionExpression(_fn_expr) => {
        if let Some((_insert_position, original_name, _)) =
          self.process_fn(keep_name_id, keep_name_id)
        {
          let name_ref = self.canonical_ref_for_runtime("__name");
          let (finalized_callee, _) = self.finalized_expr_for_symbol_ref(name_ref, false, false);
          expr.replace_with(|fn_expr| {
            Expression::new_keep_name_call(
              &original_name,
              fn_expr,
              finalized_callee,
              true,
              false,
              self,
            )
          });
        }
      }
      _ => {}
    }
  }

  /// Whether the output target lets the `__name` helper for classes live in the class body,
  /// in a static block or else in a private static field. Otherwise the call has to live
  /// outside the class body.
  fn can_keep_class_name_in_class_body(&self) -> bool {
    let target = &self.ctx.options.transform_options.target;
    !target.has_feature(ESFeature::ES2022ClassStaticBlock)
      || !target.has_feature(ESFeature::ES2022ClassProperties)
  }

  /// The original name a class has to keep, or `None` when it needs no `__name` call.
  fn keep_name_for_class(
    &self,
    id: Option<KeepNameId>,
    class_body: &ast::ClassBody<'ast>,
  ) -> Option<CompactStr> {
    if !self.ctx.options.keep_names {
      return None;
    }
    let keep_name_id = id?;
    // Skip if the class already has a static `name` property/method
    if Self::class_body_has_static_name(class_body) {
      return None;
    }
    match keep_name_id {
      // CompactStr variant doesn't need conflict resolution - it's already a direct name
      KeepNameId::CompactStr(name) => Some(name.clone()),
      KeepNameId::SymbolId(_) | KeepNameId::ReferenceId(_) => {
        let (original_name, _) = self.get_keep_name_info(keep_name_id)?;
        Some(CompactStr::new(original_name))
      }
    }
  }

  fn keep_name_helper_for_class(
    &self,
    id: Option<KeepNameId>,
    class_body: &ast::ClassBody<'ast>,
  ) -> Option<ClassElement<'ast>> {
    if !self.can_keep_class_name_in_class_body() {
      return None;
    }
    let original_name = self.keep_name_for_class(id, class_body)?;
    let only_default = Self::class_body_has_unknown_static_key(class_body);
    let name_ref = self.canonical_ref_for_runtime("__name");
    let (finalized_callee, _) = self.finalized_expr_for_symbol_ref(name_ref, false, false);
    if !self.ctx.options.transform_options.target.has_feature(ESFeature::ES2022ClassStaticBlock) {
      return Some(ClassElement::new_static_block_keep_name(
        &original_name,
        finalized_callee,
        only_default,
        self,
      ));
    }
    // Static elements run in order, so a first private static field sets the name before
    // the class's own static fields read it, as the static block does.
    let key = Self::unused_private_name(class_body);
    Some(ClassElement::new_private_static_field_keep_name(
      &key,
      &original_name,
      finalized_callee,
      only_default,
      self,
    ))
  }

  /// A private name that `body` neither declares nor references, nested classes included,
  /// so that a field added under it captures no other `#name`: `_`, then `_2`, `_3`, ...
  fn unused_private_name(body: &ast::ClassBody<'ast>) -> String {
    struct PrivateNames<'a>(FxHashSet<&'a str>);
    impl<'a> oxc::ast_visit::VisitJs<'a> for PrivateNames<'a> {
      fn visit_private_identifier(&mut self, it: &ast::PrivateIdentifier<'a>) {
        self.0.insert(it.name.as_str());
      }
    }
    let mut names = PrivateNames(FxHashSet::default());
    oxc::ast_visit::VisitJs::visit_class_body(&mut names, body);
    let mut name = String::from("_");
    let mut i = 2;
    while names.0.contains(name.as_str()) {
      name = format!("_{i}");
      i += 1;
    }
    name
  }

  /// `__name(<class expr>, "<name>")` for targets with neither class static blocks
  /// nor class fields.
  fn wrap_class_expr_with_keep_name(
    &self,
    id: Option<KeepNameId>,
    expr: &mut ast::Expression<'ast>,
  ) {
    let ast::Expression::ClassExpression(class_expression) = expr.without_parentheses() else {
      return;
    };
    let Some(original_name) = self.keep_name_for_class(id, &class_expression.body) else {
      return;
    };
    let only_default = Self::class_body_has_unknown_static_key(&class_expression.body);
    let name_ref = self.canonical_ref_for_runtime("__name");
    let (finalized_callee, _) = self.finalized_expr_for_symbol_ref(name_ref, false, false);
    expr.replace_with(|class_expr| {
      Expression::new_keep_name_call(
        &original_name,
        class_expr,
        finalized_callee,
        true,
        only_default,
        self,
      )
    });
  }

  /// Check if a class body has a static `name` property, method, or accessor.
  fn class_body_has_static_name(body: &ast::ClassBody<'ast>) -> bool {
    Self::static_keys(body).any(|key| key.static_name().is_some_and(|name| name == "name"))
  }

  /// Whether a class body has a static member whose computed key has no known name, such as
  /// `static [key]() {}`. The key can be `name` at runtime, so the class gets
  /// `__name(<class>, "<name>", 1)`: the helper then keeps a `name` member that the class
  /// defines. See `__name` in `runtime/runtime-base.js`.
  fn class_body_has_unknown_static_key(body: &ast::ClassBody<'ast>) -> bool {
    Self::static_keys(body).any(|key| !key.is_private_identifier() && key.static_name().is_none())
  }

  fn static_keys<'b>(
    body: &'b ast::ClassBody<'ast>,
  ) -> impl Iterator<Item = &'b ast::PropertyKey<'ast>> {
    body.body.iter().filter_map(|element| match element {
      ClassElement::MethodDefinition(method) if method.r#static => Some(&method.key),
      ClassElement::PropertyDefinition(prop) if prop.r#static => Some(&prop.key),
      ClassElement::AccessorProperty(accessor) if accessor.r#static => Some(&accessor.key),
      _ => None,
    })
  }

  fn can_hoist_keep_names(&self) -> bool {
    self.ctx.file_idx == self.ctx.chunk_idx
      && !matches!(self.ctx.wrapper_mode(), ModuleWrapperMode::InteropCjs(_))
      && !self.ctx.module.ast_usage.contains(rolldown_common::EcmaModuleAstUsage::TopLevelReturn)
  }

  /// Queues chunk-start name restoration for eligible function declarations and inserts the remaining calls in place.
  fn insert_keep_name_statements(
    &mut self,
    statements: &mut allocator::Vec<'ast, ast::Statement<'ast>>,
  ) {
    let can_hoist = self.state.contains(TraverseState::IsRootLevel) && self.can_hoist_keep_names();
    let hoisted = self.keep_name_statement_to_insert.extract_if(.., |(stmt_index, ..)| {
      can_hoist && matches!(statements[*stmt_index - 1], Statement::FunctionDeclaration(_))
    });
    self.hoisted_keep_names.extend(hoisted.map(|(_, original, renamed, _)| (original, renamed)));
    for (stmt_index, original_name, new_name, only_default) in
      self.keep_name_statement_to_insert.iter().rev()
    {
      let name_ref = self.canonical_ref_for_runtime("__name");
      let (finalized_callee, _) = self.finalized_expr_for_symbol_ref(name_ref, false, false);
      let target = Expression::new_id_ref_expr(SPAN, new_name, self);
      statements.insert(
        *stmt_index,
        ast::Statement::new_expression_statement(
          SPAN,
          Expression::new_keep_name_call(
            original_name,
            target,
            finalized_callee,
            false,
            *only_default,
            self,
          ),
          self,
        ),
      );
    }
  }

  /// Rewrites a dynamic import expression when the importee is a merged user defined chunk or a common chunk.
  ///
  /// This handles two cases:
  /// 1. If the importer and importee are in the same chunk:
  ///    Convert `import('./some-module.js')` to `Promise.resolve().then(() => importee_namespace)`
  /// 2. If the importee is in a different chunk:
  ///    Convert `import('./some-module.js')` to `import('./some-module.js').then(n => n.ns)`
  ///
  /// When the importee's chunk is an inline common chunk record, the loaded file only registers the
  /// record, so the callback reads the record from the registry first:
  /// `import('./some-module.js').then(n => (n = __share_require(id), n.ns))`. A record without a
  /// loader is registered wherever this runs, so nothing is loaded: `Promise.resolve().then(...)`.
  ///
  /// Returns `Some(Expression)` if the import was rewritten, `None` otherwise.
  fn rewrite_dynamic_import_for_merged_entry(
    &self,
    expr: &mut ast::ImportExpression<'ast>,
    importee: &NormalModule,
    importee_chunk: &Chunk,
    importee_chunk_idx: ChunkIdx,
  ) -> Option<Expression<'ast>> {
    let importee_idx = importee.idx;
    // to make sure the semantic is correct after chunk merging optimization.
    let needs_namespace_extraction = self
      .ctx
      .chunk_graph
      .common_chunk_exported_facade_chunk_namespace
      .get(&importee_chunk_idx)
      .is_some_and(|set| set.contains(&importee_idx));

    if !needs_namespace_extraction {
      return None;
    }

    let is_importer_importee_in_same_chunk = importee_chunk.modules.contains(&self.ctx.idx);
    if is_importer_importee_in_same_chunk {
      let importee_meta = &self.ctx.linking_infos[importee.idx];

      let finalized_expr = if matches!(importee_meta.wrap_kind(), WrapKind::Cjs) {
        let importee_wrapper_ref = self.ctx.linking_infos[importee.idx].wrapper_ref.unwrap();

        let (finalized_importee_wrapper_ref, _) =
          self.finalized_expr_for_symbol_ref(importee_wrapper_ref, false, false);

        let finalized_to_esm = self.finalized_expr_for_runtime_symbol("__toESM");

        // require_xxx()
        let wrapper_ref_call_expr = ast::Expression::new_call_expression(
          SPAN,
          finalized_importee_wrapper_ref,
          None,
          [],
          false,
          self,
        );

        // __toESM(require_xxx(), isNodeMode)
        Expression::new_to_esm_wrapper(
          finalized_to_esm,
          wrapper_ref_call_expr,
          self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
          self,
        )
      } else if let Some(targets) =
        self.ctx.order_wrap_state.consumer_local_namespace_targets(importee_idx)
      {
        let (finalized_namespace, _) =
          self.finalized_expr_for_symbol_ref(importee.namespace_object_ref, false, false);
        self.wrapped_esm_init_targets_with_namespace_expr(targets, finalized_namespace)
      } else if let Some(target) =
        self.ctx.order_wrap_state.esm_init_target(importee_idx, importee_meta)
      {
        // (init_xxx(), namespace_exports) — the `esm_init_target` view covers both interop
        // `WrapKind::Esm` wrappers and execution-order wrappers, so a merged dynamic entry
        // carries its trigger inline instead of resurrecting the facade chunk.
        debug_assert!(!target.tla_tainted);
        let wrapper_call_expr = self.wrapped_esm_init_call_expr(importee_idx, SPAN, true, false);

        let (finalized_namespace, _) =
          self.finalized_expr_for_symbol_ref(importee.namespace_object_ref, false, false);

        Expression::new_seq_in_parens(wrapper_call_expr, finalized_namespace, self)
      } else {
        let (finalized_expr, _) =
          self.finalized_expr_for_symbol_ref(importee.namespace_object_ref, false, false);
        finalized_expr
      };

      Some(Expression::new_promise_resolve_then(finalized_expr, self))
    } else {
      // If the dynamic entry point is merged into another common chunk, we should
      // convert `import('./some-module.js')` to `import('./some-module.js').then(n => n.ns)`
      //                                                                                 ^^ points to the dynamic entry module namespace
      // For CJS format, convert to `Promise.resolve().then(() => require('./some-module.js')).then(n => n.ns)`
      // For CJS modules with wrap_kind Cjs, convert to `import('./chunk.js').then(n => __toESM(n.require_xxx()))`
      // For ESM modules with wrap_kind Esm, convert to `import('./chunk.js').then(n => (n.init_xxx(), n.namespace))`
      let importee_meta = &self.ctx.linking_infos[importee_idx];
      let wrap_kind = importee_meta.wrap_kind();
      // Interop `WrapKind::Esm` wrappers and execution-order wrappers share the same
      // `.then(n => (n.init_xxx(), n.namespace))` shape via the `esm_init_target` view.
      let forwards_namespace =
        self.ctx.chunk_graph.entry_facade_forwards_namespace(importee_chunk_idx, importee_idx);
      let consumer_local_targets = self
        .ctx
        .order_wrap_state
        .consumer_local_namespace_targets(importee_idx)
        .filter(|_| !forwards_namespace);
      let init_target = (!forwards_namespace
        && !matches!(wrap_kind, WrapKind::Cjs)
        && consumer_local_targets.is_none())
      .then(|| self.ctx.order_wrap_state.esm_init_target(importee_idx, importee_meta))
      .flatten();

      // For wrapped modules, look up the wrapper_ref; for others, look up the namespace symbol
      let primary_export_symbol = if matches!(wrap_kind, WrapKind::Cjs) {
        importee_meta.wrapper_ref
      } else if consumer_local_targets.is_some() {
        self.ctx.modules[importee_idx].namespace_object_ref()
      } else if let Some(target) = &init_target {
        Some(target.wrapper_ref)
      } else {
        self.ctx.modules[importee_idx].namespace_object_ref()
      };

      let primary_export_name = primary_export_symbol.and_then(|sym| {
        importee_chunk.exports_to_other_chunks.get(&sym).and_then(|names| names.first())
      });

      let record_read = self.inline_record_read(importee_chunk_idx);

      // For ESM-init wrapped modules, we also need the namespace symbol
      let namespace_export_name = if init_target.is_some() || consumer_local_targets.is_some() {
        self.ctx.modules[importee_idx].namespace_object_ref().and_then(|ns_ref| {
          importee_chunk.exports_to_other_chunks.get(&ns_ref).and_then(|names| names.first())
        })
      } else {
        None
      };

      match primary_export_name {
        Some(name) => {
          let base_expr = if matches!(self.ctx.options.format, OutputFormat::Cjs) {
            let import_path = self.ctx.chunk.import_path_for(importee_chunk);
            // require('./some-module.js')
            let require_call_expr = ast::Expression::new_call_expression(
              SPAN,
              ast::Expression::new_identifier(SPAN, "require", self),
              None,
              [ast::Argument::new_string_literal(
                expr.span,
                oxc::ast::ast::Str::from_str_in(&import_path, self),
                None,
                self,
              )],
              false,
              self,
            );
            // Promise.resolve().then(() => require('./some-module.js'))
            Expression::new_promise_resolve_then(require_call_expr, self)
          } else if self
            .ctx
            .inline_state
            .record(importee_chunk_idx)
            .is_some_and(|record| record.loader.is_none())
          {
            Expression::new_promise_resolve(self)
          } else {
            let import_expr = expr.take_in_box(self);
            Expression::ImportExpression(import_expr)
          };

          if matches!(wrap_kind, WrapKind::Cjs) {
            // For CJS modules: import('./chunk.js').then(n => __toESM(n.require_xxx()))
            let finalized_to_esm = self.finalized_expr_for_runtime_symbol("__toESM");
            let call_expr = CallExpression::new_then_call_cjs_wrapper_with_to_esm(
              base_expr,
              record_read,
              name,
              finalized_to_esm,
              self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
              self,
            );
            Some(Expression::CallExpression(call_expr))
          } else if let Some(targets) = consumer_local_targets {
            let Some(ns_name) = namespace_export_name else {
              tracing::warn!(
                module = %importee.stable_id,
                chunk = importee_chunk_idx.index(),
                "Consumer-local dynamic entry has no namespace export."
              );
              return None;
            };
            let mut wrapper_names = Vec::with_capacity(targets.len());
            for &target in targets {
              let wrapper_ref = self.wrapped_esm_init_target_wrapper_ref(target);
              let Some(wrapper_name) = importee_chunk
                .exports_to_other_chunks
                .get(&wrapper_ref)
                .and_then(|names| names.first())
              else {
                tracing::warn!(
                  module = %importee.stable_id,
                  chunk = importee_chunk_idx.index(),
                  "Consumer-local dynamic entry is missing an init-target export."
                );
                return None;
              };
              wrapper_names.push(wrapper_name.as_str());
            }
            let call_expr = CallExpression::new_then_call_esm_wrappers_with_namespace(
              base_expr,
              record_read,
              &wrapper_names,
              ns_name,
              self,
            );
            Some(Expression::CallExpression(call_expr))
          } else if init_target.is_some() {
            // For ESM-init wrapped modules: import('./chunk.js').then(n => (n.init_xxx(), n.namespace))
            if let Some(ns_name) = namespace_export_name {
              let call_expr = CallExpression::new_then_call_esm_wrappers_with_namespace(
                base_expr,
                record_read,
                &[name],
                ns_name,
                self,
              );
              Some(Expression::CallExpression(call_expr))
            } else {
              tracing::warn!(
                module = %importee.stable_id,
                chunk = importee_chunk_idx.index(),
                "ESM wrapped module has wrapper but no namespace export."
              );
              None
            }
          } else {
            let call_expr =
              CallExpression::new_then_extract_property(base_expr, record_read, name, self);
            Some(Expression::CallExpression(call_expr))
          }
        }
        None => {
          tracing::warn!(
            module = %importee.stable_id,
            chunk = importee_chunk_idx.index(),
            "Merged dynamic entry module has no export name in exports_to_other_chunks. \
            This indicates an inconsistent state in the chunk graph where the module is marked as merged \
            but its namespace export is not properly tracked."
          );
          None
        }
      }
    }
  }

  /// `__share_require(id)` when `chunk_idx` is an inline common chunk record: its registered copy,
  /// read by the record chunk's export names. See internal-docs/inline-common-chunks/design.md.
  fn inline_record_read(&self, chunk_idx: ChunkIdx) -> Option<Expression<'ast>> {
    let record = self.ctx.inline_state.record(chunk_idx)?;
    Some(Expression::new_call_with_arg(
      self.finalized_expr_for_runtime_symbol("__share_require"),
      Expression::new_string_literal(
        SPAN,
        oxc::ast::ast::Str::from_str_in(&record.id, self),
        None,
        self,
      ),
      false,
      self,
    ))
  }

  /// `with { type: "json" }`, or `None` without attributes.
  fn new_with_clause(
    &self,
    attributes: &ImportAttributes,
  ) -> Option<allocator::Box<'ast, ast::WithClause<'ast>>> {
    if attributes.is_empty() {
      return None;
    }
    let entries = attributes.iter().map(|(key, value)| {
      let key = if is_validate_identifier_name(key) {
        ast::ImportAttributeKey::new_identifier(SPAN, ast::Str::from_str_in(key, self), self)
      } else {
        ast::ImportAttributeKey::new_string_literal(
          SPAN,
          ast::Str::from_str_in(key, self),
          None,
          self,
        )
      };
      let value = ast::StringLiteral::new(SPAN, ast::Str::from_str_in(value, self), None, self);
      ast::ImportAttribute::new(SPAN, key, value, self)
    });
    Some(ast::WithClause::boxed(
      SPAN,
      ast::WithClauseKeyword::With,
      oxc::allocator::Vec::from_iter_in(entries, self),
      self,
    ))
  }

  /// An own key in an object initializer. The computed form of `__proto__` avoids setting the
  /// object's prototype.
  fn own_data_property_key(&self, name: &str) -> ast::PropertyKey<'ast> {
    let value = ast::Str::from_str_in(name, self);
    if name == "__proto__" {
      ast::PropertyKey::new_string_literal(SPAN, value, None, self)
    } else if is_validate_identifier_name(name) {
      ast::PropertyKey::new_static_identifier(SPAN, value, self)
    } else {
      ast::PropertyKey::new_static_string_literal(SPAN, value, None, self)
    }
  }

  /// Makes the options of `import()` of an external carry the module's final attributes, like
  /// the `with` clause of a static import (`ecmascript/format/esm.rs`). `written` is what the
  /// scanner read from the options; options it read nothing from are only replaced when there
  /// are attributes to render.
  fn rewrite_external_import_options(
    &self,
    expr: &mut ast::ImportExpression<'ast>,
    written: &ImportAttributes,
    attributes: &ImportAttributes,
  ) {
    if written == attributes {
      self.rename_import_options_assert_key(expr);
      return;
    }
    if attributes.is_empty() {
      expr.options = None;
      return;
    }
    let entries = attributes.iter().map(|(key, value)| {
      let key = self.own_data_property_key(key);
      let value =
        ast::Expression::new_string_literal(SPAN, ast::Str::from_str_in(value, self), None, self);
      ObjectPropertyKind::new_object_property(SPAN, key, value, false, self)
    });
    let with = ast::Expression::new_object_expression(
      SPAN,
      oxc::allocator::Vec::from_iter_in(entries, self),
      self,
    );
    expr.options = Some(ast::Expression::new_object_expression(
      SPAN,
      [ObjectPropertyKind::new_object_property(
        SPAN,
        ast::PropertyKey::new_static_identifier(SPAN, "with", self),
        with,
        false,
        self,
      )],
      self,
    ));
  }

  /// Engines ignore a legacy `assert` key in the options of `import()`, so it becomes `with`,
  /// unless the options already have one.
  fn rename_import_options_assert_key(&self, expr: &mut ast::ImportExpression<'ast>) {
    let Some(Expression::ObjectExpression(options)) = &mut expr.options else { return };
    if options
      .properties
      .iter()
      .filter_map(ObjectPropertyKind::key)
      .any(|key| key.is_specific_static_name("with"))
    {
      return;
    }
    for property in &mut options.properties {
      let key = match property {
        ObjectPropertyKind::ObjectProperty(property) => &mut property.key,
        ObjectPropertyKind::MethodProperty(property) => &mut property.key,
        ObjectPropertyKind::SpreadProperty(_) => continue,
      };
      if key.is_specific_static_name("assert") {
        *key = ast::PropertyKey::new_static_identifier(SPAN, "with", self);
      }
    }
  }

  fn rewrite_specifier(&self, source: &mut Expression<'ast>, path: &str) {
    let value = ast::Str::from_str_in(path, self);
    if let Expression::StringLiteral(literal) = source {
      literal.value = value.into();
      literal.raw = None;
    } else {
      let replacement = Expression::new_string_literal(source.span(), value, None, self);
      replacement.set_node_id(source.node_id());
      *source = replacement;
    }
  }

  fn try_rewrite_import_expression(&mut self, node: &mut ast::Expression<'ast>) -> bool {
    let mut dev_chunk_import_id = None;
    let rewritten = self.rewrite_import_expression(node, &mut dev_chunk_import_id);
    if let Some(importee_id) = dev_chunk_import_id {
      self.wrap_dev_chunk_import(node, &importee_id);
    }
    rewritten
  }

  /// `__rolldown_runtime__.importChunk("x", () => <import>, 1)`, where `<import>` is the rewritten
  /// `import()` of a full-build chunk. The chunk holds the code of the output the page loaded. See
  /// internal-docs/hmr/design.md ("Plain `import()` of a full-build chunk").
  fn wrap_dev_chunk_import(&self, node: &mut ast::Expression<'ast>, importee_id: &str) {
    let is_node_mode = self.ctx.module.should_consider_node_esm_spec_for_dynamic_import();
    node.replace_with(|import_expr| {
      let mut args = allocator::Vec::from_iter_in(
        [
          ast::Argument::new_string_literal(
            SPAN,
            oxc::ast::ast::Str::from_str_in(importee_id, self),
            None,
            self,
          ),
          ast::Argument::from(Expression::new_arrow_returning(import_expr, self)),
        ],
        self,
      );
      if is_node_mode {
        args.push(ast::Argument::new_numeric_literal(SPAN, 1.0, None, self));
      }
      Expression::new_call_expression(
        SPAN,
        Expression::new_member_access_expr("__rolldown_runtime__", "importChunk", self),
        None,
        args,
        false,
        self,
      )
    });
  }

  /// Sets `dev_chunk_import_id` to the module that the rewritten `import()` of a full-build chunk
  /// loads, in dev mode.
  #[expect(clippy::too_many_lines)]
  fn rewrite_import_expression(
    &mut self,
    node: &mut ast::Expression<'ast>,
    dev_chunk_import_id: &mut Option<String>,
  ) -> bool {
    let ast::Expression::ImportExpression(expr) = node else {
      return false;
    };

    let (Some(str), Some(rec_idx)) =
      (expr.source.as_static_module_request(), self.ctx.module.imports.get(&expr.node_id()))
    else {
      // No import record — a computed specifier or a `/* @vite-ignore */`-ed call. The target is
      // unknown, so a second argument cannot be dropped: `require()` takes no attributes and the
      // callee may well be external, where attributes are load-bearing. Keep the native
      // `import()` in that case. Returning `false` also lets the walker descend into the options
      // expression so any reference inside it is still finalized.
      if matches!(self.ctx.options.format, OutputFormat::Cjs)
        && !self.ctx.options.dynamic_import_in_cjs
        && expr.options.is_none()
      {
        // Transform `import(expr)` to `Promise.resolve().then(() => __toESM(require(expr)))`.
        // The specifier moves into the `require()` call, and the walker does not visit a rewritten
        // node, so finalize the references in the specifier now.
        oxc::ast_visit::VisitJsMut::visit_expression(self, &mut expr.source);
        let to_esm_fn_name = self.finalized_expr_for_runtime_symbol("__toESM");
        node.replace_with(|old| {
          let ast::Expression::ImportExpression(import_expr) = old else { unreachable!() };
          let require_call = Expression::new_call_with_arg(
            ast::Expression::new_identifier(SPAN, "require", self),
            import_expr.unbox().source,
            false,
            self,
          );
          let wrapped = Expression::new_to_esm_wrapper(
            to_esm_fn_name,
            require_call,
            self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
            self,
          );
          Expression::new_promise_resolve_then(wrapped, self)
        });
        return true;
      }
      self.rename_import_options_assert_key(expr);
      return false;
    };

    let mut needs_to_esm_helper = false;
    let rec = &self.ctx.module.import_records[*rec_idx];
    let Some(importee_idx) = rec.resolved_module else {
      // Unresolved: nothing to point somewhere else. Report "rewritten" only when there is no
      // options expression left to walk into.
      self.rename_import_options_assert_key(expr);
      return expr.options.is_none();
    };

    // Must come before the chunk lookup below, which would otherwise point the import at the
    // proxy's own chunk — a chunk nothing fetches.
    if self.ctx.options.is_dev_mode_enabled()
      && let Module::Normal(importee) = &self.ctx.modules[importee_idx]
      && is_lazy_proxy(&importee.id)
    {
      let is_node_mode = self.ctx.module.should_consider_node_esm_spec_for_dynamic_import();
      *node = create_request_lazy_call(&importee.stable_id, is_node_mode, self);
      return true;
    }

    match &self.ctx.modules[importee_idx] {
      Module::Normal(importee) => {
        // A lazy module: an `import.defer()` target, or a module of a deferred closure in its own
        // dynamic entry chunk (`ChunkGraph::lazy_dynamic_defer_host`). The chunk of the module does
        // not evaluate it at load. `import.defer()` loads that chunk and gathers the async
        // dependencies. `import()` loads it and calls `init_x()`. An `import.defer()` target with
        // no interop wrapper (a JSON module) can run at load, but its chunk also exports
        // `x_deferred`. Thus `import()` of it reads `x_exports`, after `init_x()` when
        // `strictExecutionOrder` gives it an execution-order wrapper.
        let is_defer = rec.is_defer_phase();
        let importee_info = &self.ctx.linking_infos[importee_idx];
        if self.ctx.chunk_graph.dynamic_import_reads_defer_bindings(
          importee_idx,
          importee_info,
          is_defer,
        ) && let Some(new_expr) =
          self.rewrite_dynamic_import_of_defer_target(Some(&mut **expr), importee_idx, is_defer)
        {
          *node = new_expr;
          return true;
        }
        let Some(&importee_chunk_idx) =
          self.ctx.chunk_graph.entry_module_to_entry_chunk.get(&importee_idx)
        else {
          // TODO: probably we should add the reason why it is replaced with `void 0`(just like webpack) when upstream support codegen with specific operation
          *node = ast::Expression::new_void_0(SPAN, self);
          return true;
        };
        let Some(importee_chunk) = self.ctx.chunk_graph.chunk_table.get(importee_chunk_idx) else {
          return false;
        };

        // The importee is bundled, so the second argument is inert and is dropped here. Import
        // attributes only reach the output for external imports, which render them from
        // `ExternalModule.attributes`. For an internal module they only take part in resolving the
        // module, which is already done. Dropping them makes `import(spec, options)` produce byte-identical
        // output to `import(spec)`: the specifier below is redirected at the chunk that actually
        // holds the module, and the merged-entry and CJS rewrites apply as usual. Keeping the
        // argument instead would emit a specifier the source wrote for a file the bundle never
        // emits.
        //
        // Trade accepted: an options *expression* with side effects is no longer evaluated when
        // the target is internal. The argument is spec'd as an object literal carrying `with`, and
        // such a call site does not resolve today anyway, so nothing that worked stops working.
        expr.options = None;

        // An inline common chunk record is no file: an `import()` from another chunk loads the
        // record's loader, if it has one.
        let loaded_chunk = match self.ctx.inline_state.record(importee_chunk_idx) {
          Some(record) => record.loader.map(|loader| &self.ctx.chunk_graph.chunk_table[loader]),
          None => Some(importee_chunk),
        };
        if let Some(loaded_chunk) = loaded_chunk {
          let import_path = self.ctx.chunk.import_path_for(loaded_chunk);
          self.rewrite_specifier(&mut expr.source, &import_path);
        }

        if self.ctx.options.is_dev_mode_enabled()
          && matches!(self.ctx.options.format, OutputFormat::Esm)
        {
          *dev_chunk_import_id = Some(importee.stable_id.to_string());
        }

        if let Some(rewritten_expr) = self.rewrite_dynamic_import_for_merged_entry(
          expr,
          importee,
          importee_chunk,
          importee_chunk_idx,
        ) {
          // the `toESM` is properly handled inside `rewrite_dynamic_import_for_merged_entry`
          *node = rewritten_expr;
          return true;
        }

        // Convert `import('./foo.mjs')` to `Promise.resolve().then(function() { return require('foo.mjs') })`
        // when format is CJS
        if matches!(self.ctx.options.format, OutputFormat::Cjs) {
          let import_path = self.ctx.chunk.import_path_for(importee_chunk);
          // require('foo.mjs')
          let mut require_call_expr = ast::Expression::new_call_expression(
            SPAN,
            ast::Expression::new_identifier(SPAN, "require", self),
            None,
            [ast::Argument::new_string_literal(
              expr.span,
              oxc::ast::ast::Str::from_str_in(&import_path, self),
              None,
              self,
            )],
            false,
            self,
          );

          // A chunk rendered in `OutputExports::Default` mode assigns its default export to
          // `module.exports` itself, so `require('foo.mjs')` already is that value and must not be
          // read through `.default`.
          let importee_chunk_is_default_only =
            matches!(importee_chunk.output_exports, OutputExports::Default);

          if importee.exports_kind.is_commonjs() {
            // Inline __toDynamicImportESM: __toESM(require('foo.mjs').default, isNodeMode)
            let to_esm_fn_name = self.finalized_expr_for_runtime_symbol("__toESM");

            // require('foo.mjs').default, or require('foo.mjs') when the chunk is default-only
            let cjs_module_expr = if importee_chunk_is_default_only {
              require_call_expr
            } else {
              ast::Expression::new_static_member_expression(
                SPAN,
                require_call_expr,
                ast::IdentifierName::new(SPAN, "default", self),
                false,
                self,
              )
            };

            // __toESM(require('foo.mjs').default, isNodeMode)
            require_call_expr = Expression::new_to_esm_wrapper(
              to_esm_fn_name,
              cjs_module_expr,
              self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
              self,
            );
          } else if importee_chunk_is_default_only {
            require_call_expr = self.default_only_namespace_expr(require_call_expr);
          }

          *node = Expression::new_promise_resolve_then(require_call_expr, self);
          return true;
        }

        needs_to_esm_helper = importee.exports_kind.is_commonjs();
      }
      Module::External(importee) => {
        // `import.defer('ext')` keeps its phase in ESM output. `apply_import_defer_support`
        // lowers the deferred imports of an IIFE or UMD build with a deferred external module.
        if rec.is_defer_phase() && matches!(self.ctx.options.format, OutputFormat::Esm) {
          expr.phase = Some(ast::ImportPhase::Defer);
        }
        self.rewrite_external_import_options(expr, &rec.attributes, &importee.attributes);
        // The path is rendered like the one of a static import, with or without options.
        let file_name = importee.get_file_name(self.ctx.resolved_paths);
        let import_path = importee.import_path_from_file_name(self.ctx.chunk, file_name.clone());
        if str != import_path.as_str() {
          self.rewrite_specifier(&mut expr.source, &import_path);
        }
        if expr.options.is_some() {
          // Attributes are load-bearing for an external import: the host resolves the specifier
          // and `with { type: 'json' }` picks the module type. Do not lower the call to
          // `require()`, which cannot carry attributes. In CommonJS output, `import.defer()` thus
          // becomes `import()`, with a warning.
          if rec.is_defer_phase() && matches!(self.ctx.options.format, OutputFormat::Cjs) {
            self.lowered_external_dynamic_defer_imports.push((expr.span, true));
          }
          return false;
        }
        // `import.defer('ext')` in CommonJS output with `dynamicImportInCjs: false`:
        // `(async () => __deferNsCached("ext", () => __toESMCached("ext", require("ext"))))()`.
        // The first access to a key loads `ext`, as for the static form. Each call gives the
        // deferred namespace object of the static form with the same interop mode. The form does
        // not call `.then` (test262 `promise-prototype-then-not-called.js`).
        //
        // With `dynamicImportInCjs: true`, the call keeps the native `import()` of the build with
        // the option off, with a warning. A `require()` throws for an ES module with top-level
        // await (`ERR_REQUIRE_ASYNC_MODULE`), but `import()` loads it. See
        // internal-docs/import-defer/design.md.
        if rec.is_defer_phase() && matches!(self.ctx.options.format, OutputFormat::Cjs) {
          if self.ctx.options.dynamic_import_in_cjs {
            self.lowered_external_dynamic_defer_imports.push((expr.span, false));
            return false;
          }
          let node_mode = self.ctx.module.should_consider_node_esm_spec_for_dynamic_import();
          node.replace_with(|old| {
            let ast::Expression::ImportExpression(import_expr) = old else { unreachable!() };
            let require_call = Expression::new_call_with_arg(
              ast::Expression::new_identifier(SPAN, "require", self),
              import_expr.unbox().source,
              false,
              self,
            );
            let namespace = self.cjs_namespace_helper_call(
              "__toESMCached",
              self.external_cjs_cache_key(&file_name),
              require_call,
              node_mode,
            );
            let deferred_ns = self.deferred_ns_cached_call(
              self.external_cjs_cache_key(&file_name),
              namespace,
              node_mode,
            );
            self.async_arrow_iife(None, deferred_ns)
          });
          return true;
        }
        // Convert `import("external")` to `Promise.resolve().then(() => __toESM(require("external")))`
        // when format is CJS and dynamicImportInCjs is false
        if matches!(self.ctx.options.format, OutputFormat::Cjs)
          && !self.ctx.options.dynamic_import_in_cjs
        {
          let to_esm_fn_name = self.finalized_expr_for_runtime_symbol("__toESM");
          node.replace_with(|old| {
            let ast::Expression::ImportExpression(import_expr) = old else { unreachable!() };
            let require_call = Expression::new_call_with_arg(
              ast::Expression::new_identifier(SPAN, "require", self),
              import_expr.unbox().source,
              false,
              self,
            );
            let wrapped = Expression::new_to_esm_wrapper(
              to_esm_fn_name,
              require_call,
              self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
              self,
            );
            Expression::new_promise_resolve_then(wrapped, self)
          });
          return true;
        }
      }
    }

    if needs_to_esm_helper {
      // Turn `import('./some-cjs-module.js')` into `import('./some-cjs-module.js').then((m) => __toESM(m.default, isNodeMode))`
      // Inline __toDynamicImportESM

      // __toESM
      let to_esm_fn_name = self.finalized_expr_for_runtime_symbol("__toESM");

      // `import('./some-cjs-module.js')`
      node.replace_with(|original_import_expr| {
        // Build arrow function: (m) => __toESM(m.default, isNodeMode)
        // m.default
        let m_default_expr = ast::Expression::new_static_member_expression(
          SPAN,
          ast::Expression::new_identifier(SPAN, "m", self),
          ast::IdentifierName::new(SPAN, "default", self),
          false,
          self,
        );

        // __toESM(m.default, isNodeMode)
        let to_esm_call = Expression::new_to_esm_wrapper(
          to_esm_fn_name,
          m_default_expr,
          self.ctx.module.should_consider_node_esm_spec_for_dynamic_import(),
          self,
        );

        // (m) => __toESM(m.default, isNodeMode)
        let arrow_fn = ast::Argument::new_arrow_function_expression(
          SPAN,
          false, // async
          None,
          ast::FormalParameters::boxed(
            SPAN,
            ast::FormalParameterKind::ArrowFormalParameters,
            [ast::FormalParameter::new(
              SPAN,
              [],
              ast::BindingPattern::new_binding_identifier(SPAN, "m", self),
              None,
              None,
              false,
              None,
              false,
              false,
              self,
            )],
            None,
            self,
          ),
          None,
          ast::ArrowFunctionBody::from(to_esm_call),
          self,
        );

        // `import('./some-cjs-module.js').then
        let callee = ast::Expression::new_static_member_expression(
          SPAN,
          original_import_expr,
          ast::IdentifierName::new(SPAN, "then", self),
          false,
          self,
        );

        // `import('./some-cjs-module.js').then((m) => __toESM(m.default, isNodeMode))`
        ast::Expression::new_call_expression(SPAN, callee, None, [arrow_fn], false, self)
      });
    }

    true
  }

  /// if the json module prop needs to inline, we would just rewrite the inlined prop to
  /// `EmptyStatement`
  fn try_inline_json_module_prop(&mut self, it: &mut Statement<'ast>) -> Option<()> {
    let json_module_inlined_prop = self.json_module_inlined_prop.as_mut()?;
    let decl = it.as_declaration_mut()?;
    let ast::Declaration::VariableDeclaration(var_decl) = decl else {
      return None;
    };
    let first_decl = var_decl.declarations.first_mut()?;
    // Bail out early if there's no initializer; both arms below rely on it being `Some`.
    first_decl.init.as_ref()?;
    // For synthesis json module, only last symbol of var stmt is `None`, since it is a generated
    // manually.
    let id = first_decl.id.get_binding_identifier()?.symbol_id.get();
    match id {
      Some(id) => {
        if self.ctx.linking_info.is_inlined_json_key(
          self.ctx.module,
          self.ctx.symbol_db,
          (self.ctx.idx, id).into(),
        ) {
          json_module_inlined_prop.insert(id, first_decl.init.take()?);
          *it = ast::Statement::new_empty_statement(SPAN, self);
        }
      }
      None => {
        // It is `json export default stmt`. e.g.
        // ```js
        // ...snip
        // export default { foo, bar };
        // ```
        //
        let Some(Expression::ObjectExpression(obj_expr)) = first_decl.init.as_mut() else {
          return None;
        };

        for ele in &mut obj_expr.properties {
          let ObjectPropertyKind::ObjectProperty(prop) = ele else {
            continue;
          };
          let Some(identifier) = prop.value.as_identifier() else {
            continue;
          };
          let reference_id = identifier.reference_id();
          let Some(symbol_id) = self.scope.symbol_id_for(reference_id) else {
            continue;
          };
          let Some(replaced_expr) = json_module_inlined_prop.remove(&symbol_id) else {
            continue;
          };
          prop.value = replaced_expr;
        }
      }
    }

    Some(())
  }
}

impl<'ast> GetAstBuilder<'ast> for ScopeHoistingFinalizer<'_, 'ast> {
  type Builder = AstBuilder<'ast>;

  #[inline]
  fn builder(&self) -> &AstBuilder<'ast> {
    &self.ast_builder
  }
}

impl<'ast> GetAllocator<'ast> for ScopeHoistingFinalizer<'_, 'ast> {
  #[inline]
  fn allocator(&self) -> &'ast Allocator {
    self.ast_builder.allocator()
  }
}

struct SpanRewriter(Span);

impl oxc::ast_visit::VisitJsMut<'_> for SpanRewriter {
  fn visit_span(&mut self, span: &mut Span) {
    *span = self.0;
  }
}

/// Returns the result of [`ScopeHoistingFinalizer::namespace_object_is_open`] for the module
/// `module_idx`. This function gets each input as an argument, so the unit tests below can call
/// it without a finalizer.
fn is_namespace_object_open(
  linking_info: &LinkingMetadata,
  order_wrap_state: &OrderWrapState,
  module_idx: ModuleIdx,
) -> bool {
  linking_info.has_dynamic_exports
    || !linking_info.star_exports_from_external_modules.is_empty()
    || order_wrap_state.has_dynamic_reexport_overlay(module_idx)
}

#[cfg(test)]
mod tests {
  use oxc::semantic::SymbolId;
  use rolldown_common::{ImportRecordIdx, ModuleIdx, StmtInfoIdx, SymbolRef};

  use super::is_namespace_object_open;
  use crate::{
    stages::generate_stage::order_wrap_state::{
      OrderImportKey, OrderImportOverlay, OrderWrapState,
    },
    types::linking_metadata::LinkingMetadata,
  };

  /// Returns a state with one overlay. The overlay belongs to an `export *` record of `importer`.
  fn state_with_overlay(importer: ModuleIdx, reexports_dynamic_exports: bool) -> OrderWrapState {
    let importee = ModuleIdx::new(9);
    let overlay = OrderImportOverlay { reexports_dynamic_exports, ..OrderImportOverlay::default() };
    let mut state = OrderWrapState::default();
    state.insert_import_overlay(
      OrderImportKey {
        importer,
        // Statement 0 is the namespace statement. So the overlay uses statement 1.
        statement: StmtInfoIdx::new(1),
        record: ImportRecordIdx::new(0),
      },
      overlay,
      SymbolRef::from((importer, SymbolId::from_usize(0))),
      SymbolRef::from((importee, SymbolId::from_usize(0))),
    );
    state
  }

  /// The overlay has an out-of-date copy of the `has_dynamic_exports` flag of the importee. The
  /// flags of the module say that its namespace object is closed, but the overlay still has
  /// `reexports_dynamic_exports`. The overlay writer reads this copy to decide if it emits
  /// `__reExport` into the namespace object. So the object must stay open. No build makes this
  /// state today. See the overlay condition in `ScopeHoistingFinalizer::namespace_object_is_open`.
  #[test]
  fn stale_dynamic_reexport_overlay_keeps_namespace_open() {
    let module = ModuleIdx::new(1);
    let linking_info = LinkingMetadata::default();
    // Without the overlay, the flags of the module keep the namespace object closed.
    assert!(!is_namespace_object_open(&linking_info, &OrderWrapState::default(), module));

    assert!(is_namespace_object_open(&linking_info, &state_with_overlay(module, true), module));
  }

  #[test]
  fn overlay_without_dynamic_reexport_keeps_namespace_closed() {
    let module = ModuleIdx::new(1);

    assert!(!is_namespace_object_open(
      &LinkingMetadata::default(),
      &state_with_overlay(module, false),
      module
    ));
  }

  #[test]
  fn dynamic_reexport_overlay_of_other_module_keeps_namespace_closed() {
    let module = ModuleIdx::new(1);
    let other_module = ModuleIdx::new(2);

    assert!(!is_namespace_object_open(
      &LinkingMetadata::default(),
      &state_with_overlay(other_module, true),
      module
    ));
  }

  #[test]
  fn module_flags_open_namespace_without_overlay() {
    let module = ModuleIdx::new(1);
    let state = OrderWrapState::default();

    let mut dynamic_exports = LinkingMetadata::default();
    dynamic_exports.has_dynamic_exports = true;
    assert!(is_namespace_object_open(&dynamic_exports, &state, module));

    let mut external_star = LinkingMetadata::default();
    external_star.star_exports_from_external_modules.push(ImportRecordIdx::new(0));
    assert!(is_namespace_object_open(&external_star, &state, module));
  }
}
