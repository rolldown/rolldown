use oxc::{
  ast::{ast, builder::AstBuilder},
  ast_visit::{VisitJs, walk_js},
  semantic::{NodeId, ReferenceId},
};
use oxc_ecmascript::constant_evaluation::ConstantEvaluation;
use rolldown_common::{
  EcmaViewMeta, GetLocalDb, MemberExprRefResolutionMap, ModuleIdx, SymbolOrMemberExprRef, SymbolRef,
};
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::rayon::{IntoParallelRefMutIterator, ParallelIterator};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_scanner::const_eval::{ConstEvalCtx, contains_object_literal};

use super::LinkStage;

impl LinkStage<'_> {
  /// Remove dependencies that finalization will discard or inline, even without minification.
  /// See internal-docs/constant-branches/implementation.md.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn prune_constant_branches(&mut self) {
    if self.options.treeshake.is_none() || self.global_constant_symbol_map.is_empty() {
      return;
    }
    let smart_inline = self.options.optimization.is_inline_const_smart_mode();
    let multi_pass_inline = self.options.optimization.inline_const_pass() > 1;
    let mut contextual_constants: FxHashMap<SymbolRef, InlinedReadKind> = FxHashMap::default();
    if smart_inline {
      let mut owner_is_pure: FxHashMap<ModuleIdx, bool> = FxHashMap::default();
      for (&symbol, constant) in &self.global_constant_symbol_map {
        if constant.safe_to_inline
          || constant.commonjs_export
          || self.symbols.get(symbol).namespace_alias.is_some()
        {
          continue;
        }
        let is_pure = *owner_is_pure.entry(symbol.owner).or_insert_with(|| {
          !self.module_table[symbol.owner].side_effects().has_side_effects()
            && !self.metas[symbol.owner].has_side_effectful_dependency(&self.module_table.modules)
        });
        if is_pure && (!multi_pass_inline || self.is_direct_literal_constant(symbol)) {
          contextual_constants.insert(symbol, InlinedReadKind::Pure);
        } else if !is_pure && self.is_direct_literal_constant(symbol) {
          contextual_constants.insert(symbol, InlinedReadKind::Effectful);
        }
      }
    }
    let track_contextual_reads = !contextual_constants.is_empty();
    self
      .stmt_infos
      .par_iter_mut()
      .zip(self.metas.par_iter_mut())
      .zip(self.ast_table.par_iter_mut())
      .with_min_len(rolldown_utils::rayon::MIN_LEN_LIGHT)
      .enumerate()
      .for_each(|(idx, ((stmt_infos, meta), ast))| {
        let module_idx = ModuleIdx::new(idx);
        let Some(module) = self.module_table[module_idx].as_normal() else { return };
        if module.meta.contains(EcmaViewMeta::Eval) {
          return;
        }
        let Some(ast) = ast else { return };
        ast.program_cell().with_dependent(|owner, dep| {
          let scope = self.symbols.local_db(module_idx).scoping();
          let constants = FxHashMap::default();
          let get_constant = |reference_id: ReferenceId| {
            let symbol = scope.get_reference(reference_id).symbol_id()?;
            let symbol_ref: SymbolRef = (module_idx, symbol).into();
            let canonical_ref = self.symbols.canonical_ref_for(symbol_ref);
            let constant = self.global_constant_symbol_map.get(&canonical_ref)?;
            // CJS properties are not immutable ESM bindings.
            (!constant.commonjs_export && canonical_ref.is_not_reassigned(&self.symbols))
              .then_some(&constant.value)
          };
          let eval_ctx = ConstEvalCtx {
            ast: AstBuilder::new(&owner.allocator),
            scope,
            constant_map: &constants,
            overrode_get_constant_value_from_reference_id: Some(&get_constant),
          };
          let classify_inlined_read = |symbol: SymbolRef| -> Option<InlinedReadKind> {
            let canonical_ref = self.symbols.canonical_ref_for(symbol);
            (canonical_ref.owner != module_idx)
              .then(|| contextual_constants.get(&canonical_ref).copied())
              .flatten()
          };
          let resolved_members = &meta.resolved_member_expr_refs;
          for (stmt, (stmt_idx, info)) in
            dep.program.body.iter().zip(stmt_infos.infos.iter_mut_enumerated().skip(1))
          {
            // Import lowering adds synthetic references to these statements. Until those
            // references and import records can be pruned together, leave them untouched.
            if !info.import_records.is_empty()
              || !info.referenced_symbols.iter().any(|reference| {
                let symbol = match reference {
                  SymbolOrMemberExprRef::MemberExpr(member) if track_contextual_reads => {
                    member.represent_symbol_ref(resolved_members).unwrap_or(member.object_ref)
                  }
                  _ => *reference.symbol_ref(),
                };
                let canonical_ref = self.symbols.canonical_ref_for(symbol);
                self.global_constant_symbol_map.contains_key(&canonical_ref)
              })
            {
              continue;
            }
            let mut visitor = BranchVisitor {
              eval_ctx: &eval_ctx,
              branches: &mut meta.constant_branches,
              module_idx,
              resolved_members,
              classify_inlined_read: track_contextual_reads
                .then_some(&classify_inlined_read as &dyn Fn(SymbolRef) -> Option<InlinedReadKind>),
              live_symbols: FxHashSet::default(),
              live_references: FxHashSet::default(),
              dead_symbols: FxHashSet::default(),
              dead_references: FxHashSet::default(),
              inlined_symbols: FxHashSet::default(),
              inlined_references: FxHashSet::default(),
              dropped_inlined_members: FxHashSet::default(),
              kept_inlined_members: FxHashSet::default(),
              in_dead_branch: false,
              in_smart_inline_context: false,
              changed: false,
            };
            visitor.visit_statement(stmt);
            if visitor.changed {
              let inlined_reads = &mut meta.inlined_constant_reads;
              // Preserve scan/link dependencies that have no matching AST reference.
              info.referenced_symbols.retain(|reference| match reference {
                SymbolOrMemberExprRef::Symbol(symbol) => {
                  if symbol.owner != module_idx || visitor.live_symbols.contains(&symbol.symbol) {
                    return true;
                  }
                  if visitor.inlined_symbols.contains(&symbol.symbol) {
                    let canonical_ref = self.symbols.canonical_ref_for(*symbol);
                    if contextual_constants.get(&canonical_ref) == Some(&InlinedReadKind::Pure) {
                      return false;
                    }
                    inlined_reads
                      .get_or_insert_with(Default::default)
                      .symbols
                      .insert((stmt_idx, symbol.symbol));
                    return true;
                  }
                  !visitor.dead_symbols.contains(&symbol.symbol)
                }
                SymbolOrMemberExprRef::MemberExpr(member) => {
                  if !member.is_write {
                    if visitor.dropped_inlined_members.contains(&member.node_id) {
                      return false;
                    }
                    if visitor.kept_inlined_members.contains(&member.node_id) {
                      inlined_reads
                        .get_or_insert_with(Default::default)
                        .members
                        .insert(member.node_id);
                      return true;
                    }
                    if !resolved_members.contains_key(&member.node_id)
                      && member.reference_id.is_some_and(|id| {
                        visitor.inlined_references.contains(&id)
                          && !visitor.live_references.contains(&id)
                      })
                    {
                      let canonical_ref = self.symbols.canonical_ref_for(member.object_ref);
                      if contextual_constants.get(&canonical_ref) == Some(&InlinedReadKind::Pure) {
                        return false;
                      }
                      inlined_reads
                        .get_or_insert_with(Default::default)
                        .members
                        .insert(member.node_id);
                      return true;
                    }
                  }
                  member.reference_id.is_none_or(|id| {
                    !visitor.dead_references.contains(&id) || visitor.live_references.contains(&id)
                  })
                }
              });
            }
          }
        });
      });
  }

  /// Whether `canonical_ref` is declared directly without referencing other symbols, so it is
  /// neither an alias nor a value folded from other constants.
  fn is_direct_literal_constant(&self, canonical_ref: SymbolRef) -> bool {
    let owner = canonical_ref.owner;
    if self.module_table[owner].as_normal().is_none() {
      return false;
    }
    let stmts = self.stmt_infos[owner].declared_stmts_by_symbol(&canonical_ref);
    !stmts.is_empty()
      && stmts
        .iter()
        .all(|&stmt_idx| self.stmt_infos[owner][stmt_idx].referenced_symbols.is_empty())
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InlinedReadKind {
  Pure,
  Effectful,
}

struct BranchVisitor<'a, 'b, 'ast> {
  eval_ctx: &'a ConstEvalCtx<'a, 'ast>,
  branches: &'b mut FxHashMap<NodeId, bool>,
  module_idx: ModuleIdx,
  resolved_members: &'a MemberExprRefResolutionMap,
  classify_inlined_read: Option<&'a dyn Fn(SymbolRef) -> Option<InlinedReadKind>>,
  live_symbols: FxHashSet<oxc::semantic::SymbolId>,
  live_references: FxHashSet<ReferenceId>,
  dead_symbols: FxHashSet<oxc::semantic::SymbolId>,
  dead_references: FxHashSet<ReferenceId>,
  inlined_symbols: FxHashSet<oxc::semantic::SymbolId>,
  inlined_references: FxHashSet<ReferenceId>,
  dropped_inlined_members: FxHashSet<NodeId>,
  kept_inlined_members: FxHashSet<NodeId>,
  in_dead_branch: bool,
  in_smart_inline_context: bool,
  changed: bool,
}

impl<'ast> BranchVisitor<'_, '_, 'ast> {
  fn visit_smart_inline_expression(&mut self, expr: &ast::Expression<'ast>) {
    let previous = std::mem::replace(&mut self.in_smart_inline_context, true);
    self.visit_expression(expr);
    self.in_smart_inline_context = previous;
  }
}

impl<'ast> VisitJs<'ast> for BranchVisitor<'_, '_, 'ast> {
  fn visit_expression(&mut self, it: &ast::Expression<'ast>) {
    // Match the scope-hoisting finalizer's smart inlining contexts before symbol inclusion.
    if self.in_smart_inline_context
      && !self.in_dead_branch
      && let Some(classify) = self.classify_inlined_read
    {
      if let ast::Expression::Identifier(identifier) = it
        && let Some(id) = identifier.reference_id.get()
        && let Some(symbol) = self.eval_ctx.scope.get_reference(id).symbol_id()
        && classify((self.module_idx, symbol).into()).is_some()
      {
        self.inlined_symbols.insert(symbol);
        self.inlined_references.insert(id);
        self.changed = true;
        return;
      }
      if let Some(member) = it.get_member_expr()
        && let Some(resolution) = self.resolved_members.get(&member.node_id())
        && resolution.target_commonjs_exported_symbol.is_none()
        && let Some(symbol) = resolution.resolved
        && let Some(kind) = classify(symbol)
      {
        if kind == InlinedReadKind::Pure {
          if resolution
            .depended_refs
            .iter()
            .all(|dep| [self.module_idx, symbol.owner].contains(&dep.owner))
          {
            self.dropped_inlined_members.insert(member.node_id());
            self.changed = true;
          }
        } else {
          self.kept_inlined_members.insert(member.node_id());
          self.changed = true;
        }
      }
    }
    walk_js::walk_expression(self, it);
  }

  fn visit_identifier_reference(&mut self, it: &ast::IdentifierReference<'ast>) {
    if let Some(id) = it.reference_id.get() {
      let (references, symbols) = if self.in_dead_branch {
        (&mut self.dead_references, &mut self.dead_symbols)
      } else {
        (&mut self.live_references, &mut self.live_symbols)
      };
      references.insert(id);
      if let Some(symbol) = self.eval_ctx.scope.get_reference(id).symbol_id() {
        symbols.insert(symbol);
      }
    }
  }

  fn visit_if_statement(&mut self, it: &ast::IfStatement<'ast>) {
    self.visit_smart_inline_expression(&it.test);
    if !self.in_dead_branch
      && let Some(value) = it.test.evaluate_value_to_boolean(self.eval_ctx)
      // oxc converts an object literal with the default `toString`, but the program can change
      // that result. `try_extract_const_literal` uses the same rule.
      && !contains_object_literal(&it.test)
      // Deleting a branch with hoisted declarations needs additional bookkeeping.
      && !has_hoisted_declarations(if value { it.alternate.as_ref() } else { Some(&it.consequent) })
    {
      self.changed = true;
      self.branches.insert(it.node_id(), value);
      if value {
        self.visit_statement(&it.consequent);
      } else if let Some(alternate) = &it.alternate {
        self.visit_statement(alternate);
      }
      self.in_dead_branch = true;
      if value {
        if let Some(alternate) = &it.alternate {
          self.visit_statement(alternate);
        }
      } else {
        self.visit_statement(&it.consequent);
      }
      self.in_dead_branch = false;
    } else {
      self.visit_statement(&it.consequent);
      if let Some(alternate) = &it.alternate {
        self.visit_statement(alternate);
      }
    }
  }

  fn visit_conditional_expression(&mut self, it: &ast::ConditionalExpression<'ast>) {
    self.visit_smart_inline_expression(&it.test);
    if !self.in_dead_branch
      && let Some(value) = it.test.evaluate_value_to_boolean(self.eval_ctx)
      && !contains_object_literal(&it.test)
    {
      self.changed = true;
      self.branches.insert(it.node_id(), value);
      self.visit_expression(if value { &it.consequent } else { &it.alternate });
      self.in_dead_branch = true;
      self.visit_expression(if value { &it.alternate } else { &it.consequent });
      self.in_dead_branch = false;
    } else {
      self.visit_expression(&it.consequent);
      self.visit_expression(&it.alternate);
    }
  }

  fn visit_logical_expression(&mut self, it: &ast::LogicalExpression<'ast>) {
    if self.in_dead_branch {
      walk_js::walk_logical_expression(self, it);
      return;
    }
    let previous = std::mem::replace(&mut self.in_smart_inline_context, true);
    let executes_rhs = match it.operator {
      ast::LogicalOperator::And => it.left.evaluate_value_to_boolean(self.eval_ctx),
      ast::LogicalOperator::Or => it.left.evaluate_value_to_boolean(self.eval_ctx).map(|v| !v),
      ast::LogicalOperator::Coalesce => it.left.evaluate_value(self.eval_ctx).map(|value| {
        matches!(
          value,
          oxc_ecmascript::constant_evaluation::ConstantValue::Null
            | oxc_ecmascript::constant_evaluation::ConstantValue::Undefined
        )
      }),
    };
    if executes_rhs == Some(false) && !contains_object_literal(&it.left) {
      self.changed = true;
      self.branches.insert(it.node_id(), false);
      self.visit_expression(&it.left);
      self.in_dead_branch = true;
      self.visit_expression(&it.right);
      self.in_dead_branch = false;
    } else {
      walk_js::walk_logical_expression(self, it);
    }
    self.in_smart_inline_context = previous;
  }
}

fn has_hoisted_declarations(stmt: Option<&ast::Statement<'_>>) -> bool {
  struct Detector(bool);
  impl<'ast> VisitJs<'ast> for Detector {
    fn visit_variable_declaration(&mut self, it: &ast::VariableDeclaration<'ast>) {
      self.0 |= it.kind == ast::VariableDeclarationKind::Var;
    }
    fn visit_function(&mut self, it: &ast::Function<'ast>, _flags: oxc::semantic::ScopeFlags) {
      self.0 |= it.r#type == ast::FunctionType::FunctionDeclaration;
    }
    fn visit_arrow_function_expression(&mut self, _it: &ast::ArrowFunctionExpression<'ast>) {}
  }
  let mut detector = Detector(false);
  if let Some(stmt) = stmt {
    detector.visit_statement(stmt);
  }
  detector.0
}
