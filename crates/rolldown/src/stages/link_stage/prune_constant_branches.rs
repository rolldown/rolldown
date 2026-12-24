use oxc::{
  ast::{ast, builder::DummyAstBuilder},
  ast_visit::{VisitJs, walk_js},
  semantic::{NodeId, ReferenceId, SymbolId},
};
use oxc_ecmascript::constant_evaluation::ConstantEvaluation;
use rolldown_common::{EcmaViewMeta, GetLocalDb, ModuleIdx, SymbolOrMemberExprRef, SymbolRef};
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::rayon::{IntoParallelRefMutIterator, ParallelIterator};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::ast_scanner::StmtInfoSource;
use crate::ast_scanner::const_eval::{ConstEvalCtx, contains_object_literal};

use super::LinkStage;

impl LinkStage<'_> {
  /// Remove dead branch references and record smart-inlined reads for cross-chunk linking.
  /// See internal-docs/constant-branches/implementation.md.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn prune_constant_branches(&mut self) {
    if self.options.treeshake.is_none() || self.global_constant_symbol_map.is_empty() {
      return;
    }
    let shared_constants = self.shared_inline_constants();
    self
      .stmt_infos
      .par_iter_mut()
      .zip(self.metas.par_iter_mut())
      .zip(self.ast_table.par_iter_mut())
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
          let resolved_members = &meta.resolved_member_expr_refs;
          let is_direct_import_of = |symbol: SymbolId, target_owner: ModuleIdx| {
            let local: SymbolRef = (module_idx, symbol).into();
            let Some(import) = module.named_imports.get(&local) else { return false };
            module.import_records[import.record_idx].resolved_module == Some(target_owner)
          };
          let can_inline_symbol = |symbol: SymbolId| {
            let local: SymbolRef = (module_idx, symbol).into();
            let canonical = self.symbols.canonical_ref_for(local);
            canonical.owner != module_idx
              && is_direct_import_of(symbol, canonical.owner)
              && shared_constants.contains(&canonical)
          };
          let can_inline_member = |member_node_id: NodeId, root_symbol: SymbolId| {
            let Some(resolution) = resolved_members.get(&member_node_id) else { return false };
            if resolution.target_commonjs_exported_symbol.is_some() {
              return false;
            }
            let Some(resolved) = resolution.resolved else { return false };
            let canonical = self.symbols.canonical_ref_for(resolved);
            canonical.owner != module_idx
              && shared_constants.contains(&canonical)
              && is_direct_import_of(root_symbol, canonical.owner)
              && resolution
                .depended_refs
                .iter()
                .all(|dep| dep.owner == module_idx || dep.owner == canonical.owner)
          };
          // The finalizer substitutes a direct named CommonJS import from its
          // namespace alias. Use only local, unique, initialized properties that
          // survived the linker's mutation checks. Keep the import for its effects.
          let named_cjs_constant = |binding: SymbolRef| {
            let &owner = meta.named_import_to_cjs_module.get(&binding)?;
            let alias = self.symbols.get(binding).namespace_alias.as_ref()?;
            let target = self.module_table[owner].as_normal()?;
            if alias.property_name == "default"
              || !target.meta.contains(EcmaViewMeta::SafelyTreeshakeCommonjs)
              || target.exec_order >= module.exec_order
            {
              return None;
            }
            let export = target.named_exports.get(&alias.property_name)?;
            let constant = self.global_constant_symbol_map.get(&export.referenced)?;
            (constant.commonjs_export
              && constant.safe_to_inline
              && !self.import_cycles.same_cycle(&self.module_table.modules, module_idx, owner))
            .then_some(&constant.value)
          };
          let constants = FxHashMap::default();
          let get_constant = |reference_id: ReferenceId| {
            let symbol = scope.get_reference(reference_id).symbol_id()?;
            let symbol_ref: SymbolRef = (module_idx, symbol).into();
            let canonical_ref = self.symbols.canonical_ref_for(symbol_ref);
            let Some(constant) = self.global_constant_symbol_map.get(&canonical_ref) else {
              return named_cjs_constant(symbol_ref);
            };
            (!constant.commonjs_export && canonical_ref.is_not_reassigned(&self.symbols))
              .then_some(&constant.value)
          };
          let eval_ctx = ConstEvalCtx {
            ast: DummyAstBuilder::new(&owner.allocator),
            scope,
            constant_map: &constants,
            overrode_get_constant_value_from_reference_id: Some(&get_constant),
          };
          for (stmt, (stmt_idx, info)) in dep
            .program
            .body
            .iter()
            .flat_map(StmtInfoSource::iter)
            .zip(stmt_infos.infos.iter_mut_enumerated().skip(1))
          {
            // Import lowering adds synthetic references to these statements. Until those
            // references and import records can be pruned together, leave them untouched.
            if !info.import_records.is_empty()
              || !info.referenced_symbols.iter().any(|reference| {
                let symbol_ref = match reference {
                  SymbolOrMemberExprRef::Symbol(symbol_ref) => Some(*symbol_ref),
                  SymbolOrMemberExprRef::MemberExpr(member_expr) => {
                    member_expr.represent_symbol_ref(resolved_members)
                  }
                };
                symbol_ref.is_some_and(|symbol_ref| {
                  let canonical_ref = self.symbols.canonical_ref_for(symbol_ref);
                  self.global_constant_symbol_map.contains_key(&canonical_ref)
                    || named_cjs_constant(symbol_ref).is_some()
                })
              })
            {
              continue;
            }
            let mut visitor = BranchVisitor {
              eval_ctx: &eval_ctx,
              can_inline_symbol: (!shared_constants.is_empty())
                .then_some(&can_inline_symbol as &dyn Fn(SymbolId) -> bool),
              can_inline_member: (!shared_constants.is_empty())
                .then_some(&can_inline_member as &dyn Fn(NodeId, SymbolId) -> bool),
              branches: &mut meta.constant_branches,
              live_symbols: FxHashSet::default(),
              live_references: FxHashSet::default(),
              dead_symbols: FxHashSet::default(),
              dead_references: FxHashSet::default(),
              inlined_reads: SmallVec::new(),
              in_dead_branch: false,
              in_smart_inline_context: false,
              changed: false,
            };
            stmt.visit(&mut visitor);
            // A smart-inlined read still determines which entries load the constant module.
            // Removing it here can move an unrelated side effect into an earlier chunk (#12276).
            if !visitor.inlined_reads.is_empty() {
              let reads = meta.smart_inlined_reads.get_or_insert_with(Default::default);
              for (id, symbol) in visitor.inlined_reads {
                // A named import may also be the root of a member read like `X.length`.
                reads.members.insert(id);
                if let Some(symbol) = symbol {
                  visitor.dead_symbols.remove(&symbol);
                  if !visitor.live_symbols.contains(&symbol) {
                    reads.symbols.insert((stmt_idx, (module_idx, symbol).into()));
                  }
                }
              }
            }
            if visitor.changed {
              // Keep a binding if even one read still needs it. Synthetic dependencies
              // without a corresponding IdentifierReference also stay live.
              info.referenced_symbols.retain(|reference| match reference {
                SymbolOrMemberExprRef::Symbol(symbol) => {
                  symbol.owner != module_idx
                    || !visitor.dead_symbols.contains(&symbol.symbol)
                    || visitor.live_symbols.contains(&symbol.symbol)
                }
                SymbolOrMemberExprRef::MemberExpr(member) => member.reference_id.is_none_or(|id| {
                  !visitor.dead_references.contains(&id) || visitor.live_references.contains(&id)
                }),
              });
            }
          }
        });
      });
  }

  fn shared_inline_constants(&self) -> FxHashSet<SymbolRef> {
    if (self.entries.len() < 2 && !self.options.preserve_modules)
      || !self.options.optimization.is_inline_const_smart_mode()
      || self.options.is_dev_mode_enabled()
    {
      return FxHashSet::default();
    }
    self
      .global_constant_symbol_map
      .iter()
      .filter_map(|(&symbol, constant)| {
        if constant.safe_to_inline || constant.commonjs_export {
          return None;
        }
        let owner = self.module_table[symbol.owner].as_normal()?;
        // Only bypass a shared leaf with no initialization to preserve. Plugins such as
        // Vite's CSS Modules plugin mark pure modules with `moduleSideEffects: false` and
        // still rely on `chunk.modules` (#12231).
        (owner.importers_idx.len() > 1
          && owner.import_records.is_empty()
          && owner.exports_kind.is_esm()
          && !owner.side_effects.has_side_effects()
          && !owner.meta.intersects(
            EcmaViewMeta::ExecutionOrderSensitive | EcmaViewMeta::PluginSetModuleSideEffectsFalse,
          )
          && self.metas[symbol.owner].wrap_kind().is_none()
          && self.symbols.get(symbol).namespace_alias.is_none())
        .then_some(symbol)
      })
      .collect()
  }
}

struct BranchVisitor<'a, 'b, 'ast> {
  eval_ctx: &'a ConstEvalCtx<'a, 'ast>,
  can_inline_symbol: Option<&'a dyn Fn(SymbolId) -> bool>,
  can_inline_member: Option<&'a dyn Fn(NodeId, SymbolId) -> bool>,
  branches: &'b mut FxHashMap<NodeId, bool>,
  live_symbols: FxHashSet<SymbolId>,
  live_references: FxHashSet<ReferenceId>,
  dead_symbols: FxHashSet<SymbolId>,
  dead_references: FxHashSet<ReferenceId>,
  inlined_reads: SmallVec<[(ReferenceId, Option<SymbolId>); 2]>,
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
    // Match `ScopeHoistingFinalizer`'s `TraverseState::SmartInlineConst` contexts before
    // statement inclusion.
    if self.in_smart_inline_context && !self.in_dead_branch {
      if let Some(can_inline) = self.can_inline_symbol
        && let ast::Expression::Identifier(ident) = it
        && let Some(id) = ident.reference_id.get()
        && let Some(symbol) = self.eval_ctx.scope.get_reference(id).symbol_id()
        && can_inline(symbol)
      {
        self.inlined_reads.push((id, Some(symbol)));
        return;
      }
      if let Some(can_inline) = self.can_inline_member
        && let Some(member) = it.get_member_expr()
        && let Some(ident) = member_chain_root_ident(member)
        && let Some(id) = ident.reference_id.get()
        && let Some(symbol) = self.eval_ctx.scope.get_reference(id).symbol_id()
        && can_inline(member.node_id(), symbol)
      {
        self.inlined_reads.push((id, None));
        return;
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
    if self.in_dead_branch {
      walk_js::walk_if_statement(self, it);
      return;
    }
    self.visit_smart_inline_expression(&it.test);
    if let Some(value) = it.test.evaluate_value_to_boolean(self.eval_ctx)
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
    if self.in_dead_branch {
      walk_js::walk_conditional_expression(self, it);
      return;
    }
    self.visit_smart_inline_expression(&it.test);
    if let Some(value) = it.test.evaluate_value_to_boolean(self.eval_ctx)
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

fn member_chain_root_ident<'a, 'ast>(
  member: &'a ast::MemberExpression<'ast>,
) -> Option<&'a ast::IdentifierReference<'ast>> {
  let mut cur = member.object();
  loop {
    match cur {
      ast::Expression::Identifier(ident) => return Some(ident),
      ast::Expression::StaticMemberExpression(inner) => cur = &inner.object,
      ast::Expression::ComputedMemberExpression(inner) => cur = &inner.object,
      _ => return None,
    }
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
