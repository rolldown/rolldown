use oxc::ast::AstType;
use oxc::ast::ast::{AssignmentTarget, JSXMemberExpression};
use oxc::{
  allocator::{self, ReplaceWith, TakeIn},
  ast::{
    ast::{self, BindingPattern, Expression, SimpleAssignmentTarget, Statement},
    match_member_expression,
  },
  ast_visit::{VisitJsMut, walk_js_mut},
  span::{GetSpan, SPAN, Span},
};
use rolldown_common::{
  ConcatenateWrappedModuleKind, EcmaModuleAstUsage, ExportsKind, MemberExprWriteKind, StmtInfoIdx,
  SymbolRef, ThisExprReplaceKind, WrapKind,
};
use rolldown_ecmascript::ToSourceString;
use rolldown_ecmascript_utils::{
  BindingPatternExt as _, EsmWrapperBodyKind, EsmWrapperCallKind, EsmWrapperDeclKind,
  EsmWrapperState, EsmWrapperStmtOptions, ExpressionFactoryExt as _, JsxExt,
  JsxMemberExpressionObjectExt, StatementFactoryExt as _,
};
use rolldown_error::EmptyImportMetaKind;

use crate::{
  module_finalizers::{FinalizedExprProcessHint, KeepNameId, ModuleWrapperMode, TraverseState},
  types::linking_metadata::{DeferredAccess, SharedDeferredEagerInit},
  utils::renamer::cjs_wrapper_fixed_params,
};

use super::ScopeHoistingFinalizer;

const CJS_AMBIENT_PATHS: [(&str, &str); 2] = [("__dirname", "dirname"), ("__filename", "filename")];

impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  /// Preserve the enclosing declaration when a catch/var name group is split to avoid an import.
  /// See internal-docs/renaming/implementation.md.
  fn preserve_renamed_catch_vars(&mut self, program: &mut ast::Program<'ast>) {
    let scoping = self.scope.scoping();
    let mut names = scoping
      .catch_var_bindings()
      .filter_map(|(catch, var)| {
        if scoping.symbol_scope_id(var) != scoping.root_scope_id() {
          return None;
        }
        let var_ref = (self.ctx.idx, var).into();
        let name = self.canonical_name_for(var_ref);
        (name != self.canonical_name_for((self.ctx.idx, catch).into())
          && self
            .ctx
            .stmt_infos
            .declared_stmts_by_symbol(&var_ref)
            .iter()
            .any(|&idx| self.ctx.linking_info.stmt_info_included.has_bit(idx)))
        .then_some(name)
      })
      .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    for name in names.into_iter().rev() {
      if self.needs_hosted_top_level_binding {
        self.top_level_var_bindings.insert(ast::Str::from_str_in(name, self).into());
      } else {
        program.body.insert(0, Statement::new_var_decl_no_init(name, self));
      }
    }
  }

  /// Returns the parameters of the CJS closure: `cjs_wrapper_fixed_params`, then the `this`
  /// binding.
  fn cjs_wrapper_params(&self) -> Vec<&str> {
    let mut params = cjs_wrapper_fixed_params(self.ctx.module).to_vec();
    params.extend(self.cjs_this_name());
    params
  }

  /// Returns the name that the finalizer prints for the top-level `this` of the module: the `this`
  /// parameter of its CJS closure. An unwrapped CommonJS entry has no CJS closure. The finalizer
  /// prints it at the top of a CJS output file, where `this` is the module `this` of Node. Thus
  /// this function returns `None` for it.
  fn cjs_this_name(&self) -> Option<&str> {
    let this_ref = self.ctx.module.ecma_view.cjs_this_ref?;
    matches!(self.ctx.wrapper_mode(), ModuleWrapperMode::InteropCjs(_))
      .then(|| self.canonical_name_for(this_ref))
  }

  /// A top-level `return` in an unwrapped CommonJS entry would also skip the chunk exports and
  /// `output.outro` printed after it, so the entry runs in an arrow function, which keeps its
  /// `this` and `arguments`.
  fn scope_top_level_return_of_unwrapped_cjs(&self, program: &mut ast::Program<'ast>) {
    if !matches!(self.ctx.linking_info.wrap_kind(), WrapKind::None)
      || !matches!(self.ctx.module.exports_kind, ExportsKind::CommonJs)
      || !self.ctx.module.ast_usage.contains(EcmaModuleAstUsage::TopLevelReturn)
      || program.body.is_empty()
    {
      return;
    }
    let body = ast::FunctionBody::boxed(SPAN, [], program.body.take_in(self), self);
    let arrow = Expression::new_arrow_function_expression(
      SPAN,
      false,
      None,
      ast::FormalParameters::boxed(SPAN, ast::FormalParameterKind::Signature, [], None, self),
      None,
      ast::ArrowFunctionBody::FunctionBody(body),
      self,
    );
    let call = Expression::new_call_expression(SPAN, arrow, None, [], false, self);
    program.body.push(Statement::new_expression_statement(SPAN, call, self));
  }

  /// Under ESM output for `platform: 'node'`, the CJS closure of a CommonJS module declares the
  /// `__dirname` and `__filename` that the module reads. See internal-docs/renaming/design.md
  /// (principle 7).
  fn should_shim_cjs_ambient_paths(&self) -> bool {
    self.ctx.options.is_esm_format_with_node_platform()
      && self.ctx.module.exports_kind.is_commonjs()
  }

  fn prepend_cjs_ambient_path_bindings(
    &self,
    statements: &mut allocator::Vec<'ast, Statement<'ast>>,
  ) {
    if !self.should_shim_cjs_ambient_paths() {
      return;
    }

    for (name, property) in CJS_AMBIENT_PATHS {
      // Only an undeclared read gets the local. The chunk reserves each unresolved name, so this
      // local captures no other reference.
      if !self.scope.scoping().root_unresolved_references().contains_key(name) {
        continue;
      }

      let init = ast::Expression::new_static_member_expression(
        SPAN,
        ast::Expression::new_import_meta(SPAN, self),
        ast::IdentifierName::new(SPAN, property, self),
        false,
        self,
      );
      statements.push(Statement::new_var_decl(name, init, self));
    }
  }

  fn try_finalize_constant_if(&mut self, it: &mut ast::Statement<'ast>) -> bool {
    let ast::Statement::IfStatement(if_stmt) = it else { return false };
    let Some(&consequent_is_live) = self.ctx.linking_info.constant_branches.get(&if_stmt.node_id())
    else {
      return false;
    };
    // Consume the link-stage decision before walking any children: references in the dead
    // branch may no longer have declarations or cross-chunk imports.
    // See internal-docs/constant-branches/implementation.md.
    let ast::Statement::IfStatement(mut if_stmt) = it.take_in(self) else { unreachable!() };
    let mut statements = allocator::Vec::new_in(self);
    let mut test = if_stmt.test.take_in(self);
    let pre = self.state;
    self.state.insert(TraverseState::SmartInlineConst);
    self.visit_expression(&mut test);
    self.state = pre;
    // Keep evaluation of the condition, including effects and exceptions, even when its
    // result is known. Literal conditions are safe to omit after constant substitution.
    if !test.is_literal() {
      statements.push(ast::Statement::new_expression_statement(if_stmt.span, test, self));
    }
    let live = if consequent_is_live {
      Some(if_stmt.consequent.take_in(self))
    } else {
      if_stmt.alternate.take()
    };
    if let Some(mut live) = live {
      self.visit_statement(&mut live);
      statements.push(live);
    }
    *it = ast::Statement::new_block_statement(if_stmt.span, statements, self);
    true
  }

  fn try_finalize_constant_expression(&mut self, expr: &mut ast::Expression<'ast>) -> bool {
    let branch = match expr {
      ast::Expression::ConditionalExpression(it) => {
        self.ctx.linking_info.constant_branches.get(&it.node_id()).copied()
      }
      ast::Expression::LogicalExpression(it) => {
        self.ctx.linking_info.constant_branches.get(&it.node_id()).copied()
      }
      _ => None,
    };
    let Some(branch) = branch else { return false };
    let span = expr.span();
    let mut expressions = allocator::Vec::new_in(self);
    match expr.take_in(self) {
      ast::Expression::ConditionalExpression(mut it) => {
        let mut test = it.test.take_in(self);
        let pre = self.state;
        self.state.insert(TraverseState::SmartInlineConst);
        self.visit_expression(&mut test);
        self.state = pre;
        expressions.push(test);
        let mut live =
          if branch { it.consequent.take_in(self) } else { it.alternate.take_in(self) };
        self.visit_expression(&mut live);
        expressions.push(live);
      }
      ast::Expression::LogicalExpression(mut it) => {
        // A logical expression yields a value, not a reference. Preserve indirect calls,
        // including `eval` and member callees, when replacing it with its left operand.
        expressions.push(ast::Expression::new_numeric_literal(SPAN, 0.0, None, self));
        let mut left = it.left.take_in(self);
        let pre = self.state;
        self.state.insert(TraverseState::SmartInlineConst);
        self.visit_expression(&mut left);
        self.state = pre;
        expressions.push(left);
      }
      _ => unreachable!(),
    }
    *expr = ast::Expression::new_sequence_expression(span, expressions, self);
    true
  }

  fn append_order_cjs_carriers(&self, program: &mut ast::Program<'ast>) {
    let carrier_keys =
      self.ctx.order_wrap_state.order_cjs_carriers_for_importee(self.ctx.idx).to_vec();
    for key in carrier_keys {
      let ast_builder = &self.ast_builder;
      let carrier =
        self.ctx.order_wrap_state.order_cjs_carrier(key).expect("order CJS carrier should exist");
      let wrapper_ref = carrier.wrapper_ref;
      let namespace_ref = carrier.namespace_ref;
      let importee = carrier.importee;
      let needs_to_esm = carrier.needs_to_esm;
      let is_node_mode = carrier.is_node_mode;
      debug_assert_eq!(importee, self.ctx.idx);

      let namespace_name = self.canonical_name_for(namespace_ref);
      program.body.push(Statement::new_var_decl_no_init(namespace_name, ast_builder));

      let importee_wrapper_ref =
        self.ctx.linking_info.wrapper_ref.expect("carrier importee should have a CJS wrapper");
      let (importee_wrapper_expr, hint) =
        self.finalized_expr_for_symbol_ref(importee_wrapper_ref, false, false);
      // The carrier is appended by its own CJS importee's finalizer, so this wrapper reference is
      // same-chunk and can never finalize into another chunk's CJS entry namespace value.
      debug_assert!(!hint.contains(FinalizedExprProcessHint::FromCjsWrapKindEntry));
      let require_call = ast::Expression::new_call_expression(
        SPAN,
        importee_wrapper_expr,
        None,
        [],
        false,
        ast_builder,
      );
      let init_expr = if needs_to_esm {
        Expression::new_to_esm_wrapper(
          self.finalized_expr_for_runtime_symbol("__toESM"),
          require_call,
          is_node_mode,
          ast_builder,
        )
      } else {
        require_call
      };
      let assignment = ast::Expression::new_assignment_expression(
        SPAN,
        ast::AssignmentOperator::Assign,
        ast::AssignmentTarget::new_assignment_target_identifier(
          SPAN,
          oxc::ast::ast::Str::from_str_in(namespace_name, ast_builder),
          ast_builder,
        ),
        init_expr,
        ast_builder,
      );
      let mut statements: allocator::Vec<'ast, Statement<'ast>> =
        allocator::Vec::new_in(ast_builder);
      statements.push(Statement::new_expression_statement(SPAN, assignment, ast_builder));

      let esm_ref = if self.ctx.options.profiler_names {
        self.canonical_ref_for_runtime("__esm")
      } else {
        self.canonical_ref_for_runtime("__esmMin")
      };
      let (esm_ref_expr, _) = self.finalized_expr_for_symbol_ref(esm_ref, false, false);
      program.body.push(Statement::new_esm_wrapper_stmt(
        EsmWrapperStmtOptions {
          binding_name: self.canonical_name_for(wrapper_ref),
          esm_fn_expr: esm_ref_expr,
          statements,
          profiler_name: self
            .ctx
            .options
            .profiler_names
            .then_some(self.ctx.module.stable_id.as_str()),
          call_kind: if self.ctx.options.optimization.is_pife_for_module_wrappers_enabled() {
            EsmWrapperCallKind::Pife
          } else {
            EsmWrapperCallKind::Plain
          },
          body_kind: EsmWrapperBodyKind::Sync,
          decl_kind: EsmWrapperDeclKind::HoistedFunction,
          state: None,
          async_deps: allocator::Vec::new_in(ast_builder),
        },
        ast_builder,
      ));
    }
  }
}

impl<'ast> VisitJsMut<'ast> for ScopeHoistingFinalizer<'_, 'ast> {
  fn enter_scope(
    &mut self,
    flags: oxc::semantic::ScopeFlags,
    _scope_id: &std::cell::Cell<Option<oxc::semantic::ScopeId>>,
  ) {
    self.scope_stack.push(flags);
    self.state.set(
      TraverseState::TopLevel,
      self.scope_stack.iter().rev().all(|flag| !flag.is_var() || flag.is_top()),
    );
    self
      .state
      .set(TraverseState::IsRootLevel, self.scope_stack.iter().rev().all(|flag| flag.is_top()));
  }

  fn leave_scope(&mut self) {
    self.scope_stack.pop();
    self.state.set(
      TraverseState::TopLevel,
      self.scope_stack.iter().rev().all(|flag| !flag.is_var() || flag.is_top()),
    );
    self
      .state
      .set(TraverseState::IsRootLevel, self.scope_stack.iter().rev().all(|flag| flag.is_top()));
  }

  fn visit_if_statement(&mut self, it: &mut ast::IfStatement<'ast>) {
    let kind = AstType::IfStatement;
    self.enter_node(kind);
    self.visit_span(&mut it.span);
    let pre = self.state;
    self.state.insert(TraverseState::SmartInlineConst);
    self.visit_expression(&mut it.test);
    self.state = pre;
    self.visit_statement(&mut it.consequent);
    if let Some(alternate) = &mut it.alternate {
      self.visit_statement(alternate);
    }
    self.leave_node(kind);
  }

  fn visit_conditional_expression(&mut self, it: &mut ast::ConditionalExpression<'ast>) {
    let kind = AstType::ConditionalExpression;
    self.enter_node(kind);
    self.visit_span(&mut it.span);
    let pre = self.state;
    self.state.insert(TraverseState::SmartInlineConst);
    self.visit_expression(&mut it.test);
    self.state = pre;
    self.visit_expression(&mut it.consequent);
    self.visit_expression(&mut it.alternate);
    self.leave_node(kind);
  }

  fn visit_logical_expression(&mut self, it: &mut ast::LogicalExpression<'ast>) {
    let pre = self.state;
    self.state.insert(TraverseState::SmartInlineConst);
    walk_js_mut::walk_logical_expression(self, it);
    self.state = pre;
  }

  fn visit_program(&mut self, program: &mut ast::Program<'ast>) {
    let last_import_stmt_idx = self.remove_unused_top_level_stmt(program);

    // Runs after `remove_unused_top_level_stmt` so statement-position init calls already sit in
    // the dedup set, and splices at the same after-imports index the HMR header uses (an HMR
    // header spliced below lands before these calls, which is fine — it is registration glue).
    let entry_init_prelude = self.entry_reexported_wrapper_init_prelude();
    let mut user_body_start = last_import_stmt_idx + entry_init_prelude.len();
    if !entry_init_prelude.is_empty() {
      program.body.splice(last_import_stmt_idx..last_import_stmt_idx, entry_init_prelude);
    }

    if self.ctx.options.is_dev_mode_enabled() {
      let hmr_header = if self.ctx.runtime.id() == self.ctx.module.idx {
        vec![]
      } else {
        // FIXME(hyf0): Module register relies on runtime module, this causes a runtime error for registering runtime module.
        // Let's skip it for now.
        self.generate_hmr_header()
      };
      user_body_start += hmr_header.len();
      program.body.splice(last_import_stmt_idx..last_import_stmt_idx, hmr_header);
    }

    let wrapper_mode = self.ctx.wrapper_mode();
    let mut group_body_start = None;
    self.needs_hosted_top_level_binding = matches!(
      wrapper_mode,
      ModuleWrapperMode::InteropEsm(_) | ModuleWrapperMode::ExecutionOrder(_)
    );

    // the order should be
    // 1. module namespace object declaration
    // 2. shimmed_exports
    // 3. hoisted_names
    // 4. wrapped module declaration
    let mut declaration_of_module_namespace_object =
      self.generate_declaration_of_module_namespace_object();

    let mut shimmed_exports =
      self.ctx.linking_info.shimmed_missing_exports.iter().collect::<Vec<_>>();
    shimmed_exports.sort_unstable_by_key(|(name, _)| name.as_str());
    shimmed_exports.into_iter().for_each(|(_name, symbol_ref)| {
      debug_assert_ne!(
        self.ctx.stmt_infos.declared_stmts_by_symbol(symbol_ref),
        [] as [StmtInfoIdx; 0]
      );
      let is_included: bool = self
        .ctx
        .stmt_infos
        .declared_stmts_by_symbol(symbol_ref)
        .iter()
        .any(|id| self.ctx.linking_info.stmt_info_included.has_bit(*id));
      if is_included {
        let canonical_name = self.canonical_name_for(*symbol_ref);
        program.body.push(Statement::new_var_decl(
          canonical_name,
          ast::Expression::new_void_0(SPAN, self),
          self,
        ));
      }
    });

    walk_js_mut::walk_program(self, program);
    self.apply_comment_moves(&program.comments);
    self.preserve_renamed_catch_vars(program);

    // Insert the remaining anonymous default function name restorations at their declarations.
    self.insert_keep_name_statements(&mut program.body);
    self.keep_name_statement_to_insert.clear();

    match wrapper_mode {
      ModuleWrapperMode::InteropCjs(wrapper_ref) => {
        let wrap_ref_name = self.canonical_name_for(wrapper_ref);
        let commonjs_ref = self.canonical_ref_for_runtime(
          self.ctx.linking_info.commonjs_wrapper_helper(self.ctx.options.profiler_names),
        );

        let (commonjs_ref_expr, _) = self.finalized_expr_for_symbol_ref(commonjs_ref, false, false);
        let mut stmts_inside_closure = allocator::Vec::new_in(self);
        // Keep UMD dependencies on their CommonJS path. See internal-docs/renaming/design.md,
        // principle 7.
        if self.scope.scoping().root_unresolved_references().contains_key("define") {
          stmts_inside_closure.push(Statement::new_var_decl_no_init("define", self));
        }
        // CJS exposes these as mutable wrapper-local bindings, not as aliases to import.meta.
        self.prepend_cjs_ambient_path_bindings(&mut stmts_inside_closure);
        stmts_inside_closure.append(&mut program.body);

        program.body.push(Statement::new_commonjs_wrapper_stmt(
          wrap_ref_name,
          commonjs_ref_expr,
          stmts_inside_closure,
          &self.cjs_wrapper_params(),
          self.ctx.linking_info.shared_deferred_cjs_target.then_some(self.ctx.module.exec_order),
          self.ctx.options.profiler_names,
          &self.ctx.module.stable_id,
          self.ctx.linking_info.is_tla_or_contains_tla_dependency,
          self,
        ));
        self.use_dev_cjs_wrapper(program);
      }
      ModuleWrapperMode::InteropEsm(target) | ModuleWrapperMode::ExecutionOrder(target) => {
        let group_kind = self.ctx.linking_info.concatenated_wrapped_module_kind;
        let old_body = program.body.take_in(self);

        let mut fn_stmts = allocator::Vec::new_in(self);
        let mut stmts_inside_closure = allocator::Vec::new_in(self);
        if self.ctx.final_esm_init_metadata.initializes_namespace(self.ctx.idx) {
          let Statement::VariableDeclaration(mut decl) =
            declaration_of_module_namespace_object.remove(0)
          else {
            unreachable!("the namespace initializer starts with a variable declaration");
          };
          let (expr, bindings) = self
            .var_declaration_to_expr_seq_and_bindings(&mut decl, TraverseState::TopLevel)
            .expect("the namespace variable must be hoistable");
          self.top_level_var_bindings.extend(bindings);
          stmts_inside_closure.push(Statement::new_expression_statement(SPAN, expr, self));
        }

        // Hoist all top-level "var" and "function" declarations out of the closure
        let mut dependency_count = stmts_inside_closure.len();
        for (i, mut stmt) in old_body.into_iter().enumerate() {
          match &mut stmt {
            ast::Statement::FunctionDeclaration(_) => {
              fn_stmts.push(stmt);
            }
            ast::match_module_declaration!(Statement) => {
              if stmt.is_typescript_syntax() {
                unreachable!(
                  "At this point, typescript module declarations should have been removed or transformed"
                )
              }
              program.body.push(stmt);
            }
            _ => {
              stmts_inside_closure.push(stmt);
              if i < user_body_start {
                dependency_count = stmts_inside_closure.len();
              }
            }
          }
        }

        // Safety net for the `init_is_noop` predictive classifier (see
        // `generate_stage::compute_wrapped_esm_init_metadata`): if a module was flagged as
        // having an empty `__esm` closure, the statements that actually land inside the closure
        // must be empty.
        // Otherwise we'd have marked a side-effecting `init_*()` as `@__PURE__` and DCE could
        // wrongly drop it. Turns any misclassification into a loud failure across the fixtures.
        debug_assert!(
          !self.ctx.final_esm_init_metadata.init_is_noop(self.ctx.idx)
            || stmts_inside_closure.is_empty(),
          "init_is_noop set but the __esm closure is non-empty for {}",
          self.ctx.module.stable_id
        );

        program.body.extend(declaration_of_module_namespace_object);
        program.body.extend(fn_stmts);

        if !self.top_level_var_bindings.is_empty() {
          let ast_builder = &self.ast_builder;
          let decorations = self.top_level_var_bindings.iter().map(|var_name| {
            ast::VariableDeclarator::new(
              SPAN,
              ast::BindingPattern::new_binding_identifier(SPAN, *var_name, ast_builder),
              None,
              None,
              false,
              ast_builder,
            )
          });
          program.body.push(Statement::new_variable_declaration(
            SPAN,
            ast::VariableDeclarationKind::Var,
            oxc::allocator::Vec::from_iter_in(decorations, ast_builder),
            false,
            ast_builder,
          ));
        }

        // The body of a root or a member of a deferred group stays after the declarations, with
        // no wrapper. `render_esm` puts the bodies of the group in the wrapper of the root.
        // See internal-docs/import-defer/implementation.md ("Deferred groups").
        match group_kind {
          ConcatenateWrappedModuleKind::None => {
            let dev_wrapper = self.can_use_dev_esm_wrapper(wrapper_mode);
            self.push_esm_wrapper_stmt(
              program,
              target.wrapper_ref,
              stmts_inside_closure,
              dependency_count,
              wrapper_mode,
            );
            if dev_wrapper {
              self.use_dev_esm_wrapper(program);
            }
            // The chunk runs this deferred module at its place, as the build without `import
            // defer` does (`ChunkGraph::deferred_modules_run_at_load`). The anchor of a moved
            // module runs the call (`ChunkGraph::run_at_load_anchors`). Such a module is not in
            // a deferred group (`group_deferred_modules`).
            // See internal-docs/import-defer/implementation.md ("Run at load").
            if self.ctx.chunk_graph.deferred_modules_run_at_load.contains(&self.ctx.idx)
              && !self.ctx.chunk_graph.run_at_load_anchors.contains_key(&self.ctx.idx)
            {
              let init_call = self.wrapped_esm_init_call_expr(self.ctx.idx, SPAN, false, true);
              program.body.push(Statement::new_expression_statement(SPAN, init_call, self));
            }
          }
          ConcatenateWrappedModuleKind::Root | ConcatenateWrappedModuleKind::Inner => {
            if matches!(group_kind, ConcatenateWrappedModuleKind::Root) {
              let root_wrapper =
                self.group_root_wrapper_text(program, target.wrapper_ref, wrapper_mode);
              self.rendered_concatenated_wrapped_module_parts.root_wrapper = Some(root_wrapper);
            }
            group_body_start = Some(program.body.len());
            program.body.extend(stmts_inside_closure);
          }
        }
      }
      ModuleWrapperMode::None => {
        program.body.splice(0..0, declaration_of_module_namespace_object);
        self.scope_top_level_return_of_unwrapped_cjs(program);
      }
    }

    self.append_order_cjs_carriers(program);

    // The run-at-load modules that `plan_declarations` moves before this module run
    // here, at their place in the order of execution (`ChunkGraph::run_at_load_anchors`).
    let anchors = &self.ctx.chunk_graph.run_at_load_anchors;
    if !anchors.is_empty() {
      for &module_idx in &self.ctx.chunk.modules {
        if anchors.get(&module_idx) == Some(&self.ctx.idx) {
          let init_call = self.wrapped_esm_init_call_expr(module_idx, SPAN, false, true);
          program.body.push(Statement::new_expression_statement(SPAN, init_call, self));
        }
      }
    }

    if self.json_module_inlined_prop.is_some() {
      if let Some(body_start) = group_body_start.as_mut() {
        *body_start = program.body[..*body_start]
          .iter()
          .filter(|stmt| !matches!(stmt, ast::Statement::EmptyStatement(_)))
          .count();
      }
      program.body.drain_filter(|item| matches!(item, ast::Statement::EmptyStatement(_)));
    }
    // After the last change to the statements of the program.
    self.rendered_concatenated_wrapped_module_parts.body_start = group_body_start;
  }

  fn visit_binding_identifier(&mut self, ident: &mut ast::BindingIdentifier<'ast>) {
    if let Some(symbol_id) = ident.symbol_id.get() {
      let symbol_ref: SymbolRef = (self.ctx.idx, symbol_id).into();

      let canonical_ref = self.ctx.symbol_db.canonical_ref_for(symbol_ref);
      let symbol = self.ctx.symbol_db.get(canonical_ref);
      assert!(symbol.namespace_alias.is_none());
      let canonical_name = self.canonical_name_for(symbol_ref);
      if ident.name != canonical_name {
        ident.name = oxc::ast::ast::Str::from_str_in(canonical_name, self).into();
      }
      ident.symbol_id.get_mut().take();
    } else {
      // Some `BindingIdentifier`s constructed by bundler don't have `SymbolId` and we just ignore them.
    }
  }

  fn visit_statement(&mut self, it: &mut ast::Statement<'ast>) {
    if self.try_finalize_constant_if(it) {
      return;
    }
    _ = self.try_inline_json_module_prop(it);

    // A declaration with no used binding loses its comments, as unwrapped, where the minifier
    // drops it with them. Checked before the walk, which clears the symbols of its bindings and
    // turns a class into a `var` declaration.
    let is_used = |id: &ast::BindingIdentifier| {
      // The finalizer creates the binding of `export default <expression>` without a symbol.
      let symbol_ref = id
        .symbol_id
        .get()
        .map_or(self.ctx.module.default_export_ref, |symbol_id| (self.ctx.idx, symbol_id).into());
      self.ctx.used_symbol_refs.contains(&symbol_ref)
    };
    let preserve_comments = if self.comment_moves.is_some()
      && self.state.contains(TraverseState::TopLevel)
      && self.needs_hosted_top_level_binding
    {
      match it {
        ast::Statement::VariableDeclaration(decl) => decl
          .declarations
          .iter()
          .any(|declarator| declarator.id.get_binding_identifiers().iter().any(|id| is_used(id))),
        ast::Statement::ClassDeclaration(class) => class.id.as_ref().is_some_and(is_used),
        _ => false,
      }
    } else {
      false
    };

    walk_js_mut::walk_statement(self, it);

    // transform top level `var a = 1, b = 1;` to `a = 1, b = 1`
    // for `__esm(() => {})` wrapping VariableDeclaration hoist
    if self.state.contains(TraverseState::TopLevel)
      && self.needs_hosted_top_level_binding
      && let ast::Statement::VariableDeclaration(decl) = it
    {
      if let Some((expr, bindings)) =
        self.var_declaration_to_expr_seq_and_bindings(decl, self.state)
      {
        self.top_level_var_bindings.extend(bindings);
        let assignment = ast::Statement::new_expression_statement(SPAN, expr, self);
        if preserve_comments {
          self.move_comments(decl.node_id(), assignment.node_id());
        }
        *it = assignment;
      }
    }
  }

  fn visit_statements(&mut self, it: &mut allocator::Vec<'ast, ast::Statement<'ast>>) {
    let previous_stmt_index = self.cur_stmt_index;
    let previous_keep_name_statement = std::mem::take(&mut self.keep_name_statement_to_insert);
    for (i, stmt) in it.iter_mut().enumerate() {
      self.cur_stmt_index = i;
      self.visit_statement(stmt);
    }

    self.insert_keep_name_statements(it);
    self.cur_stmt_index = previous_stmt_index;
    self.keep_name_statement_to_insert = previous_keep_name_statement;
  }

  fn visit_identifier_reference(&mut self, ident: &mut ast::IdentifierReference) {
    // This ensure all `IdentifierReference`s are processed
    debug_assert!(
      self.is_global_identifier_reference(ident) || ident.reference_id.get().is_none(),
      "{} doesn't get processed in {}",
      ident.name,
      self.ctx.module.repr_name
    );
  }

  fn visit_expression(&mut self, expr: &mut ast::Expression<'ast>) {
    // This runs for each expression. A module without an access to a deferred namespace pays
    // only for the empty check.
    let deferred_target = if self.ctx.linking_info.deferred_access_targets.is_empty() {
      None
    } else {
      self.prepare_deferred_access(expr)
    };
    let deferred_write = if self.ctx.linking_info.deferred_namespace_writes.is_empty() {
      None
    } else {
      self.prepare_deferred_write(expr)
    };
    let prev_skip = match deferred_write {
      Some(
        PreparedDeferredWrite::AssignOrUpdate(id) | PreparedDeferredWrite::LogicalAssign(id),
      ) => Some(self.skip_deferred_write_target.replace(id)),
      _ => None,
    };
    self.visit_expression_body(expr);
    if let Some(prev) = prev_skip {
      self.skip_deferred_write_target = prev;
    }
    if let Some(target) = deferred_target {
      self.wrap_deferred_access(expr, target);
    }
    if let Some(write) = deferred_write {
      self.wrap_deferred_write(expr, write);
    }
  }

  fn visit_jsx_closing_element(&mut self, it: &mut ast::JSXClosingElement<'ast>) {
    // The opening element already reports an element name that can't be rewritten.
    let reported = self.unsupported_jsx_element_names.len();
    walk_js_mut::walk_jsx_closing_element(self, it);
    self.unsupported_jsx_element_names.truncate(reported);
  }

  fn visit_jsx_element_name(&mut self, it: &mut ast::JSXElementName<'ast>) {
    match it {
      ast::JSXElementName::Identifier(ident) => {
        walk_js_mut::walk_jsx_identifier(self, ident);
      }
      ast::JSXElementName::IdentifierReference(identifier_reference) => {
        if let Some(new_expr) =
          self.try_rewrite_identifier_reference_expr(identifier_reference, false)
        {
          match new_expr {
            Expression::Identifier(ident_ref) => {
              *it = ast::JSXElementName::IdentifierReference(ident_ref);
            }
            Expression::StaticMemberExpression(member_expr) => {
              *it = ast::JSXElementName::MemberExpression(oxc::allocator::Box::new_in(
                JSXMemberExpression::from_ast(member_expr.unbox(), &self.ast_builder).unwrap(),
                self,
              ));
            }
            Expression::ThisExpression(this_expr) => {
              *it = ast::JSXElementName::ThisExpression(this_expr);
            }
            Expression::ComputedMemberExpression(_) => {
              self.unsupported_jsx_element_names.push(identifier_reference.span);
            }
            _ => {
              unreachable!(
                "Should always rewrite to Identifier, StaticMemberExpression, ComputedMemberExpression, or ThisExpression for JsxElementName::IdentifierReference"
              )
            }
          }
        }
      }
      ast::JSXElementName::NamespacedName(jsx_namespace_name) => {
        walk_js_mut::walk_jsx_namespaced_name(self, jsx_namespace_name);
      }
      ast::JSXElementName::MemberExpression(jsx_member_expression) => {
        if let Some(ident) = jsx_member_expression.get_identifier() {
          if let Some(new_expr) = self.try_rewrite_identifier_reference_expr(ident, false) {
            match new_expr {
              Expression::Identifier(ident_ref) => {
                jsx_member_expression.object.rewrite_ident_reference(
                  ast::JSXMemberExpressionObject::IdentifierReference(ident_ref),
                );
              }
              Expression::StaticMemberExpression(member_expr) => {
                jsx_member_expression.object.rewrite_ident_reference(
                  ast::JSXMemberExpressionObject::MemberExpression(oxc::allocator::Box::new_in(
                    // TODO: Currently only support `StaticMemberExpression`, `ThisExpression` and `IdentifierReference`.
                    // In most of scenarios, it should be enough. The ultimate solution is create
                    // an extra binding for the cjs property access then *Uppercase* the binding.
                    JSXMemberExpression::from_ast(member_expr.unbox(), &self.ast_builder).unwrap(),
                    self,
                  )),
                );
              }
              Expression::ThisExpression(this_expr) => {
                *it = ast::JSXElementName::ThisExpression(this_expr);
              }
              Expression::ComputedMemberExpression(_) => {
                self.unsupported_jsx_element_names.push(ident.span);
              }
              _ => {
                unreachable!(
                  "Should always rewrite to Identifier for JsxMemberExpression::get_identifier()"
                )
              }
            }
          }
        }
      }
      ast::JSXElementName::ThisExpression(this_expression) => {
        walk_js_mut::walk_this_expression(self, this_expression);
      }
    }
  }

  // foo.js `export const bar = { a: 0 }`
  // main.js `import * as foo_exports from './foo.js';\n foo_exports.bar.a = 1;`
  // The `foo_exports.bar.a` ast is `StaticMemberExpression(StaticMemberExpression)`, The outer StaticMemberExpression span is `foo_exports.bar.a`, the `visit_expression(Expression::MemberExpression)` is called with `foo_exports.bar`, the span is inner StaticMemberExpression.
  fn visit_member_expression(&mut self, expr: &mut ast::MemberExpression<'ast>) {
    if let Some(new_expr) = self.try_rewrite_member_expr(expr) {
      match new_expr {
        match_member_expression!(Expression) => {
          *expr = new_expr.into_member_expression();
        }
        _ => {
          unreachable!("Always rewrite to MemberExpression for nested MemberExpression")
        }
      }
    } else {
      walk_js_mut::walk_member_expression(self, expr);
    }
  }

  fn visit_object_property(&mut self, prop: &mut ast::ObjectProperty<'ast>) {
    // Ensure `{ a }` would be rewritten to `{ a: a$1 }` instead of `{ a$1 }`
    if prop.shorthand {
      if let ast::Expression::Identifier(id_ref) = &mut prop.value {
        match self.generate_finalized_expr_for_reference(id_ref, false) {
          Some(expr) => {
            prop.value = expr;
            // Oxc codegen prints `__proto__: value`, which sets the prototype, unless this flag stays set.
            prop.shorthand = prop.key.is_specific_id("__proto__");
          }
          None => {
            id_ref.reference_id.get_mut().take();
          }
        }
      }
    }

    walk_js_mut::walk_object_property(self, prop);
  }

  fn visit_object_pattern(&mut self, pat: &mut ast::ObjectPattern<'ast>) {
    self.rewrite_object_pat_shorthand(pat);

    walk_js_mut::walk_object_pattern(self, pat);
  }

  fn visit_assignment_target_property(
    &mut self,
    property: &mut ast::AssignmentTargetProperty<'ast>,
  ) {
    if let ast::AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(prop) = property {
      if let Some(target) =
        self.generate_finalized_simple_assignment_target_for_reference(&prop.binding)
      {
        let binding = if let Some(init) = prop.init.take() {
          ast::AssignmentTargetMaybeDefault::new_assignment_target_with_default(
            Span::default(),
            ast::AssignmentTarget::from(target),
            init,
            self,
          )
        } else {
          ast::AssignmentTargetMaybeDefault::from(target)
        };
        *property = ast::AssignmentTargetProperty::new_assignment_target_property_property(
          Span::default(),
          ast::PropertyKey::new_static_identifier(prop.span, prop.binding.name, self),
          binding,
          self,
        );
      } else {
        prop.binding.reference_id.get_mut().take();
      }
    }

    walk_js_mut::walk_assignment_target_property(self, property);
  }

  fn visit_simple_assignment_target(&mut self, target: &mut SimpleAssignmentTarget<'ast>) {
    if !self.ctx.linking_info.deferred_namespace_writes.is_empty()
      && let Some(member) = target.as_member_expression()
      && let node_id = member.node_id()
      && self.skip_deferred_write_target != Some(node_id)
      && self.ctx.linking_info.deferred_namespace_writes.get(&node_id)
        == Some(&MemberExprWriteKind::Assign)
    {
      if let SimpleAssignmentTarget::ComputedMemberExpression(computed) = target {
        self.visit_expression(&mut computed.expression);
        computed.object =
          self.deferred_write_throwing_proxy(Expression::new_object_expression(SPAN, [], self));
      } else {
        *target = self.deferred_write_setter_target();
      }
      return;
    }
    self.rewrite_simple_assignment_target(target);

    walk_js_mut::walk_simple_assignment_target(self, target);
  }

  fn visit_assignment_expression(&mut self, it: &mut ast::AssignmentExpression<'ast>) {
    if let AssignmentTarget::AssignmentTargetIdentifier(id) = &mut it.left {
      self.process_keep_name_for_expression(
        id.reference_id.get().map(KeepNameId::ReferenceId),
        &mut it.right,
      );
    }
    walk_js_mut::walk_assignment_expression(self, it);
  }

  fn visit_for_statement_init(&mut self, it: &mut ast::ForStatementInit<'ast>) {
    walk_js_mut::walk_for_statement_init(self, it);
    if self.state.contains(TraverseState::TopLevel)
      && self.needs_hosted_top_level_binding
      && let ast::ForStatementInit::VariableDeclaration(decl) = it
    {
      if let Some((expr, bindings)) =
        self.var_declaration_to_expr_seq_and_bindings(decl, self.state)
      {
        self.top_level_var_bindings.extend(bindings);
        *it = ast::ForStatementInit::from(expr);
      }
    }
  }

  fn visit_for_statement_left(&mut self, it: &mut ast::ForStatementLeft<'ast>) {
    walk_js_mut::walk_for_statement_left(self, it);
    // transform top level `for (var x of xs)` to `for (x of xs)` and hoist `x`
    if self.state.contains(TraverseState::TopLevel)
      && self.needs_hosted_top_level_binding
      && let ast::ForStatementLeft::VariableDeclaration(decl) = it
      && decl.kind.is_var()
      && let Some(declarator) = decl.declarations.pop()
    {
      self
        .top_level_var_bindings
        .extend(declarator.id.get_binding_identifiers().iter().map(|id| id.name));
      *it = ast::ForStatementLeft::from(declarator.id.into_assignment_target(self));
    }
  }

  fn visit_declaration(&mut self, it: &mut ast::Declaration<'ast>) {
    // keep_name transformation
    match it {
      ast::Declaration::VariableDeclaration(decl) => {
        for decl in &mut decl.declarations {
          let (BindingPattern::BindingIdentifier(id), Some(init)) = (&decl.id, decl.init.as_mut())
          else {
            continue;
          };
          self.process_keep_name_for_expression(id.symbol_id.get().map(KeepNameId::SymbolId), init);
        }
      }
      ast::Declaration::FunctionDeclaration(decl) => {
        let keep_name_id =
          decl.id.as_ref().and_then(|id| id.symbol_id.get().map(KeepNameId::SymbolId));
        if let Some((insert_position, original_name, new_name)) =
          self.process_fn(keep_name_id, keep_name_id)
        {
          self.keep_name_statement_to_insert.push((
            insert_position,
            original_name,
            new_name,
            false,
          ));
        }
      }
      ast::Declaration::ClassDeclaration(decl) => {
        // need to insert `keep_names` helper, because `get_transformed_class_decl`
        // will remove id in `class.id`
        let keep_name_id =
          decl.id.as_ref().and_then(|id| id.symbol_id.get().map(KeepNameId::SymbolId));
        if let Some(element) = self.keep_name_helper_for_class(keep_name_id, &decl.body) {
          decl.body.body.insert(0, element);
        } else if !self.can_keep_class_name_in_class_body()
          && self.keep_name_for_class(keep_name_id, &decl.body).is_some()
          && let Some((insert_position, original_name, new_name)) =
            self.process_fn(keep_name_id, keep_name_id)
        {
          let only_default = Self::class_body_has_unknown_static_key(&decl.body);
          self.keep_name_statement_to_insert.push((
            insert_position,
            original_name,
            new_name,
            only_default,
          ));
        }
        it.replace_with(|old| {
          let ast::Declaration::ClassDeclaration(class_box) = old else { unreachable!() };
          match self.get_transformed_class_decl(class_box) {
            Ok(new_decl) => new_decl,
            Err(class_box) => ast::Declaration::ClassDeclaration(class_box),
          }
        });
        // Clear symbol_id on class expression's id to prevent visit_expression
        // from inserting a duplicate __name call during walk
        // (`it` is only a `VariableDeclaration` when the class was transformed above).
        if let ast::Declaration::VariableDeclaration(var_decl) = it {
          if let Some(declarator) = var_decl.declarations.first_mut() {
            if let Some(ast::Expression::ClassExpression(class_expr)) = &mut declarator.init {
              if let Some(id) = &mut class_expr.id {
                id.symbol_id.get_mut().take();
              }
            }
          }
        }
      }
      ast::Declaration::TSTypeAliasDeclaration(_)
      | ast::Declaration::TSInterfaceDeclaration(_)
      | ast::Declaration::TSEnumDeclaration(_)
      | ast::Declaration::TSExternalModuleDeclaration(_)
      | ast::Declaration::TSNamespaceDeclaration(_)
      | ast::Declaration::TSImportEqualsDeclaration(_)
      | ast::Declaration::TSGlobalDeclaration(_) => unreachable!(),
    }

    walk_js_mut::walk_declaration(self, it);
  }
}

/// Check if an expression tree contains any optional member accesses (`?.`).
fn has_optional_member_access(expr: &Expression) -> bool {
  let mut cur = expr;
  loop {
    match cur {
      Expression::StaticMemberExpression(e) => {
        if e.optional {
          return true;
        }
        cur = &e.object;
      }
      Expression::ComputedMemberExpression(e) => {
        if e.optional {
          return true;
        }
        cur = &e.object;
      }
      _ => return false,
    }
  }
}

impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  /// In dev mode, the CommonJS wrapper at the end of `program` becomes a runtime wrapper
  /// (`use_dev_runtime_wrapper`).
  fn use_dev_cjs_wrapper(&self, program: &mut ast::Program<'ast>) {
    if self.ctx.options.is_dev_mode_enabled()
      && let Some(stmt) = program.body.last_mut()
    {
      self.use_dev_runtime_wrapper(stmt, "wrapCommonJs", None);
    }
  }

  /// Whether the next `push_esm_wrapper_stmt` pushes a `var init_x = __esmMin(...)` wrapper that
  /// becomes a runtime wrapper in dev mode.
  fn can_use_dev_esm_wrapper(&self, wrapper_mode: ModuleWrapperMode) -> bool {
    self.ctx.options.is_dev_mode_enabled()
      && self.async_dep_inits.is_none()
      && self.esm_wrapper_runtime_ref() == self.canonical_ref_for_runtime("__esmMin")
      && matches!(self.esm_wrapper_decl_kind(wrapper_mode), EsmWrapperDeclKind::Var)
  }

  /// The ESM wrapper at the end of `program` becomes a runtime wrapper
  /// (`use_dev_runtime_wrapper`).
  fn use_dev_esm_wrapper(&self, program: &mut ast::Program<'ast>) {
    let exports_var = if self.module_namespace_included {
      self.namespace_accessor(self.canonical_name_for(self.ctx.module.namespace_object_ref))
    } else {
      Expression::new_void_0(SPAN, self)
    };
    if let Some(stmt) = program.body.last_mut() {
      self.use_dev_runtime_wrapper(stmt, "wrapEsm", Some(exports_var));
    }
  }

  /// `function init_foo() { return (init_foo = __esmMin(() => { <statements> }))(); }` or the
  /// `var` form, at the end of `program`.
  fn push_esm_wrapper_stmt(
    &mut self,
    program: &mut ast::Program<'ast>,
    wrapper_ref: SymbolRef,
    statements: allocator::Vec<'ast, Statement<'ast>>,
    dependency_count: usize,
    wrapper_mode: ModuleWrapperMode,
  ) {
    let async_deps = self.async_dep_inits.take();
    let use_esm_async = async_deps.is_some();
    let esm_ref = if use_esm_async {
      self.canonical_ref_for_runtime("__esmAsync")
    } else {
      self.esm_wrapper_runtime_ref()
    };
    let async_body = if use_esm_async {
      self.ctx.linking_info.has_own_tla
    } else {
      self.ctx.linking_info.is_tla_or_contains_tla_dependency
    };
    let (esm_ref_expr, _) = self.finalized_expr_for_symbol_ref(esm_ref, false, false);
    let wrap_ref_name = self.canonical_name_for(wrapper_ref);
    program.body.push(Statement::new_esm_wrapper_stmt(
      EsmWrapperStmtOptions {
        binding_name: wrap_ref_name,
        esm_fn_expr: esm_ref_expr,
        statements,
        profiler_name: self
          .ctx
          .options
          .profiler_names
          .then_some(self.ctx.module.stable_id.as_str()),
        call_kind: if self.ctx.options.optimization.is_pife_for_module_wrappers_enabled()
          || (self.ctx.linking_info.wrapped_by_import_defer
            && self.ctx.options.optimization.is_pife_for_deferred_module_wrappers_enabled())
        {
          EsmWrapperCallKind::Pife
        } else {
          EsmWrapperCallKind::Plain
        },
        body_kind: if async_body { EsmWrapperBodyKind::Async } else { EsmWrapperBodyKind::Sync },
        decl_kind: self.esm_wrapper_decl_kind(wrapper_mode),
        state: self.esm_wrapper_state(dependency_count),
        async_deps: async_deps.unwrap_or_else(|| allocator::Vec::new_in(self)),
      },
      self,
    ));
  }

  /// The text of the init wrapper of the root of a deferred group, before and after its closure
  /// body. The renderer writes the code of the group between the two parts. The wrapper is
  /// printed with an empty closure, so the text has no code of the module, and its only `{}` is
  /// the closure body.
  fn group_root_wrapper_text(
    &mut self,
    program: &mut ast::Program<'ast>,
    wrapper_ref: SymbolRef,
    wrapper_mode: ModuleWrapperMode,
  ) -> (String, String) {
    debug_assert!(
      !self.ctx.linking_info.is_tla_or_contains_tla_dependency,
      "the root of a deferred group has a synchronous wrapper"
    );
    self.push_esm_wrapper_stmt(program, wrapper_ref, allocator::Vec::new_in(self), 0, wrapper_mode);
    let wrapper = program.body.pop().expect("`push_esm_wrapper_stmt` pushes one statement");
    let text = wrapper.to_output_source_string(self.ctx.options.charset.is_ascii());
    let text = text.trim_end();
    debug_assert_eq!(text.matches("{}").count(), 1, "one empty body in the wrapper: {text}");
    let body_start = text.find("{}").expect("the wrapper has an empty closure body") + 1;
    (text[..body_start].to_string(), text[body_start..].to_string())
  }

  /// Returns the hoisted form `function init_x()` for each module with
  /// `ModuleWrapperMode::ExecutionOrder` and for each module of a deferred closure. A call of
  /// `init_x` can run before the declaration of the module, for example from a member of a module
  /// cycle that the order puts first. A hoisted function is callable at such a call.
  /// `var init_x = ...` is not. A deferred access calls `init_x` at the position of the access, so
  /// the hoisted form does not depend on the position of the declaration. The cost: the module
  /// code sees the `arguments` of `init_x`, and direct `eval` code sees its function context.
  fn esm_wrapper_decl_kind(&self, wrapper_mode: ModuleWrapperMode) -> EsmWrapperDeclKind {
    if matches!(wrapper_mode, ModuleWrapperMode::ExecutionOrder(_))
      || (self.ctx.linking_info.wrapped_by_import_defer
        && !self.ctx.linking_info.needs_lexical_esm_wrapper)
    {
      EsmWrapperDeclKind::HoistedFunction
    } else {
      EsmWrapperDeclKind::Var
    }
  }

  /// Choose the readiness check for a deferred observation. Other wrappers use the ordinary
  /// helper for the configured profiler mode.
  fn esm_wrapper_runtime_ref(&self) -> SymbolRef {
    if self.ctx.linking_info.deferred_self_check {
      self.canonical_ref_for_runtime("__esmSync")
    } else if self.ctx.linking_info.import_defer_tracked_deps.is_some() {
      self.canonical_ref_for_runtime("__esmState")
    } else if self.ctx.options.profiler_names {
      self.canonical_ref_for_runtime("__esm")
    } else {
      self.canonical_ref_for_runtime("__esmMin")
    }
  }

  /// The `__esmState` wrapper of a tracked module (`import defer`): its dependency list
  /// `() => [init_y, ...]` (the init functions of the tracked modules that it requests, for the
  /// ready check of a deferred access), its own top-level await, and, for an async body,
  /// `__esmEnd` and `__esmFail`.
  fn esm_wrapper_state(&self, dependency_count: usize) -> Option<EsmWrapperState<'ast>> {
    let deps = self.ctx.linking_info.import_defer_tracked_deps.as_ref()?;
    Some(EsmWrapperState {
      deps: self.deferred_deps_callback(deps),
      dependency_count,
      own_tla: self.ctx.module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait),
      end_and_fail: self.ctx.linking_info.is_tla_or_contains_tla_dependency.then(|| {
        (
          self.finalized_expr_for_runtime_symbol("__esmEnd"),
          self.finalized_expr_for_runtime_symbol("__esmFail"),
        )
      }),
    })
  }

  /// The readiness walk asks this hoisted function for its record. Eager initialization uses
  /// only real module wrappers or separate `eager_*` helpers, so this record stays unevaluated
  /// and always leads to its dependencies. When the barrel also owns an async `eager_*` helper,
  /// prepend it so `__esmPrepare` and `__esmDefer` observe state `4` (`evaluating-async`) while
  /// the helper is still settling after its TLA leaves complete.
  pub(super) fn shared_deferred_deps_stmt(&self, symbol: SymbolRef) -> Statement<'ast> {
    let async_eager_init = self
      .ctx
      .linking_info
      .is_tla_or_contains_tla_dependency
      .then(|| self.ctx.linking_info.shared_deferred_eager_init.as_ref().map(|eager| eager.symbol))
      .flatten();
    Statement::new_esm_wrapper_stmt(
      EsmWrapperStmtOptions {
        binding_name: self.canonical_name_for(symbol),
        esm_fn_expr: self.finalized_expr_for_runtime_symbol("__esmState"),
        statements: allocator::Vec::new_in(self),
        profiler_name: None,
        call_kind: EsmWrapperCallKind::Plain,
        body_kind: EsmWrapperBodyKind::Sync,
        decl_kind: EsmWrapperDeclKind::HoistedFunction,
        state: Some(EsmWrapperState {
          deps: self.deferred_deps_callback_with_leading(
            async_eager_init,
            self.ctx.linking_info.import_defer_tracked_deps.as_ref().unwrap(),
          ),
          dependency_count: 0,
          own_tla: false,
          end_and_fail: None,
        }),
        async_deps: allocator::Vec::new_in(self),
      },
      self,
    )
  }

  /// Hoisted eager initializer shared by importers of a removed tracked barrel. Kept separate from
  /// `shared_deferred_deps_stmt` so eager calls never complete the readiness lookup.
  pub(super) fn shared_deferred_eager_init_stmt(
    &self,
    eager_init: &SharedDeferredEagerInit,
  ) -> Statement<'ast> {
    let is_tla = self.ctx.linking_info.is_tla_or_contains_tla_dependency;
    let mut statements = allocator::Vec::with_capacity_in(eager_init.targets.len(), self);
    for &target_idx in &eager_init.targets {
      let target_meta = &self.ctx.linking_infos[target_idx];
      let (init_ref, is_tracked, tla_tainted, mark_pure) =
        if let Some(nested) = &target_meta.shared_deferred_eager_init {
          (nested.symbol, true, target_meta.is_tla_or_contains_tla_dependency, false)
        } else {
          let target = self
            .ctx
            .order_wrap_state
            .esm_init_target(target_idx, target_meta)
            .expect("shared deferred eager init target should have a wrapper");
          (
            target.wrapper_ref,
            target_meta.import_defer_tracked_deps.is_some(),
            target.tla_tainted,
            self.ctx.final_esm_init_metadata.init_is_noop(target_idx),
          )
        };
      let call = self.tracked_init_call_expr(
        init_ref,
        is_tracked,
        tla_tainted,
        Some(eager_init.symbol),
        mark_pure,
        SPAN,
      );
      statements.push(Statement::new_expression_statement(SPAN, call, self));
    }
    Statement::new_esm_wrapper_stmt(
      EsmWrapperStmtOptions {
        binding_name: self.canonical_name_for(eager_init.symbol),
        esm_fn_expr: self.finalized_expr_for_runtime_symbol("__esmState"),
        statements,
        profiler_name: None,
        call_kind: EsmWrapperCallKind::Plain,
        body_kind: if is_tla { EsmWrapperBodyKind::Async } else { EsmWrapperBodyKind::Sync },
        decl_kind: EsmWrapperDeclKind::HoistedFunction,
        state: Some(EsmWrapperState {
          deps: self.deferred_deps_callback(&[]),
          dependency_count: 0,
          own_tla: false,
          end_and_fail: is_tla.then(|| {
            (
              self.finalized_expr_for_runtime_symbol("__esmEnd"),
              self.finalized_expr_for_runtime_symbol("__esmFail"),
            )
          }),
        }),
        async_deps: allocator::Vec::new_in(self),
      },
      self,
    )
  }

  fn deferred_deps_callback(&self, deps: &[rolldown_common::ModuleIdx]) -> Expression<'ast> {
    self.deferred_deps_callback_with_leading(None, deps)
  }

  fn deferred_deps_callback_with_leading(
    &self,
    leading: Option<SymbolRef>,
    deps: &[rolldown_common::ModuleIdx],
  ) -> Expression<'ast> {
    let elements = leading
      .into_iter()
      .chain(deps.iter().filter_map(|&dep| self.ctx.linking_infos[dep].deferred_readiness_ref()))
      .map(|wrapper_ref| self.finalized_expr_for_symbol_ref(wrapper_ref, false, false).0.into());
    let array =
      Expression::new_array_expression(SPAN, allocator::Vec::from_iter_in(elements, self), self);
    Expression::new_arrow_returning(array, self)
  }

  /// The deferred access of `expr`, if any, together with the number of source member accesses
  /// that survive rewriting. For `'foo' in ns` with a CommonJS module, it also makes the right
  /// side read `import_x`.
  #[cold]
  #[inline(never)]
  fn prepare_deferred_access(
    &self,
    expr: &mut ast::Expression<'ast>,
  ) -> Option<PreparedDeferredAccess> {
    let (node_id, access) = self.deferred_access_target(expr)?;
    if let DeferredAccess::Cjs(rec_idx) = access
      && let ast::Expression::BinaryExpression(binary_expr) = expr
    {
      // `'foo' in ns` reads `import_x`. `ns` links to the deferred namespace object.
      let namespace_ref = self.ctx.module.import_records[rec_idx].namespace_ref;
      binary_expr.right =
        Expression::new_id_ref_expr(SPAN, self.canonical_name_for(namespace_ref), self);
    }
    let surviving_props = self.deferred_access_surviving_props(expr, node_id);
    Some(PreparedDeferredAccess { access, surviving_props })
  }

  /// The deferred module that an access to a deferred namespace (`ns.foo`, `'foo' in ns`)
  /// evaluates first, along with the AST node ID used for member-expression resolution.
  fn deferred_access_target(
    &self,
    expr: &ast::Expression<'ast>,
  ) -> Option<(oxc::syntax::node::NodeId, DeferredAccess)> {
    let node_id = match expr {
      ast::Expression::BinaryExpression(binary_expr) => binary_expr.node_id(),
      ast::Expression::ChainExpression(chain_expr) => {
        chain_expr.expression.as_member_expression()?.node_id()
      }
      _ => expr.as_member_expression()?.node_id(),
    };
    let access = self.ctx.linking_info.deferred_access_targets.get(&node_id).copied()?;
    Some((node_id, access))
  }

  /// Number of source member accesses that survive rewriting of `expr`, excluding any member
  /// accesses introduced by finalizing the resolved binding itself (such as `require_dep.read` in
  /// CJS cross-chunk output or `import_source.read` for a re-exported CommonJS binding).
  fn deferred_access_surviving_props(
    &self,
    expr: &ast::Expression<'ast>,
    node_id: oxc::syntax::node::NodeId,
  ) -> usize {
    if matches!(expr, ast::Expression::BinaryExpression(_)) {
      return 0;
    }
    match self.ctx.linking_info.resolved_member_expr_refs.get(&node_id) {
      Some(resolution) => {
        // Mirrors `try_rewrite_member_expr`: an inlined constant export replaces the props up
        // to the export.
        let inlined_props = if resolution.resolved.is_none() {
          1
        } else {
          resolution
            .target_commonjs_exported_symbol
            .filter(|(sym, _, _)| self.ctx.constant_value_map.contains_key(sym))
            .map_or(0, |(_, _, export_prop_idx)| export_prop_idx + 1)
        };
        resolution.prop_and_related_span_list.len().saturating_sub(inlined_props)
      }
      None => member_chain_depth(expr),
    }
  }

  /// The body of `visit_expression`. It has one call site. `inline(always)` keeps it in
  /// `visit_expression`, so that an expression does not cost a second call.
  #[expect(clippy::inline_always, reason = "the finalizer calls this for each expression")]
  #[expect(clippy::too_many_lines)]
  #[inline(always)]
  fn visit_expression_body(&mut self, expr: &mut ast::Expression<'ast>) {
    if self.try_finalize_constant_expression(expr) {
      return;
    }
    // Handle keep_names for named class/function expressions in any expression context
    // (return statements, function args, array elements, etc.)
    if self.ctx.options.keep_names && self.ctx.runtime.id() != self.ctx.idx {
      match expr {
        ast::Expression::ClassExpression(class_expression) => {
          let class = &mut **class_expression;
          if let Some(id) = class.id.as_mut()
            && let Some(symbol_id) = id.symbol_id.get()
          {
            let keep_name_id = Some(KeepNameId::SymbolId(symbol_id));
            if let Some(element) = self.keep_name_helper_for_class(keep_name_id, &class.body) {
              class.body.body.insert(0, element);
            } else if !self.can_keep_class_name_in_class_body()
              && self.keep_name_for_class(keep_name_id, &class.body).is_some()
            {
              // Neither class static blocks nor class fields in the target: wrap the class
              // like the function expression below, `__name(class Foo$1 {}, "Foo")`.
              let canonical_name = self.canonical_name_for((self.ctx.idx, symbol_id).into());
              id.name = oxc::ast::ast::Str::from_str_in(canonical_name, self).into();
              // Clear symbol_id so that the walk neither wraps nor renames this class again.
              id.symbol_id.get_mut().take();
              self.wrap_class_expr_with_keep_name(keep_name_id, expr);
            }
          }
        }
        ast::Expression::FunctionExpression(fn_expression) => {
          if let Some(id) = fn_expression.id.as_mut() {
            if let Some(symbol_id) = id.symbol_id.get() {
              let keep_name_id = KeepNameId::SymbolId(symbol_id);
              if let Some((_insert_position, original_name, _)) =
                self.process_fn(Some(keep_name_id), Some(keep_name_id))
              {
                // Manually rename the binding identifier before clearing symbol_id
                let symbol_ref: SymbolRef = (self.ctx.idx, symbol_id).into();
                let canonical_name = self.canonical_name_for(symbol_ref);
                if id.name != canonical_name {
                  id.name = oxc::ast::ast::Str::from_str_in(canonical_name, self).into();
                }
                // Clear symbol_id to prevent double processing:
                // - visit_expression won't re-wrap when walker visits inner fn
                // - visit_binding_identifier won't re-rename
                id.symbol_id.get_mut().take();

                let name_ref = self.canonical_ref_for_runtime("__name");
                let (finalized_callee, _) =
                  self.finalized_expr_for_symbol_ref(name_ref, false, false);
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
          }
        }
        _ => {}
      }
    }

    let mut rewritten_member = None;
    match expr {
      ast::Expression::CallExpression(call_expr) => {
        self.rewrite_hot_accept_call_deps(call_expr);
        if let Some(new_expr) = self.try_rewrite_global_require_call(call_expr) {
          *expr = new_expr;
        } else {
          self.rewrite_call_callee(call_expr);
        }
      }
      ast::Expression::TaggedTemplateExpression(tagged) => {
        if let Some(new_tag) = self.try_rewrite_member_callee(&tagged.tag) {
          tagged.tag = new_tag;
        }
      }
      // `import.source()`, see internal-docs/source-phase-imports/implementation.md
      ast::Expression::ImportExpression(import_expr)
        if matches!(import_expr.phase, Some(ast::ImportPhase::Source)) =>
      {
        if self.try_rewrite_source_phase_import_expression(expr) {
          return;
        }
      }
      // inline dynamic import
      ast::Expression::ImportExpression(import_expr) => {
        // The rewrites of `import.defer()` read the phase from the import record. A path that
        // keeps the `import()` expression (a non-literal specifier, or a build that lowers the
        // deferred imports) evaluates the module like `import()`.
        if matches!(import_expr.phase, Some(ast::ImportPhase::Defer)) {
          import_expr.phase = None;
        }
        if let Some(new_expr) = self.try_rewrite_inline_dynamic_import_expr(import_expr) {
          *expr = new_expr;
        }
        if self.try_rewrite_import_expression(expr) {
          // If the import expression is rewritten, we don't need to walk it again.
          // Otherwise, it might cause infinite recursion in some cases.
          return;
        }
      }
      ast::Expression::NewExpression(new_expr) => {
        self.handle_new_url_with_string_literal_and_import_meta_url(new_expr);
      }
      ast::Expression::BinaryExpression(binary_expr) => {
        if let Some(&value) =
          self.ctx.linking_info.folded_namespace_in_checks.get(&binary_expr.node_id())
        {
          *expr = Expression::new_boolean_literal(binary_expr.span, value, self);
          return;
        }
      }
      ast::Expression::Identifier(ident_ref) => {
        if let Some(new_expr) = self.try_rewrite_identifier_reference_expr(ident_ref, false) {
          *expr = new_expr;
        }
      }
      ast::Expression::ThisExpression(this_expr) => {
        if let Some(kind) =
          self.ctx.module.ecma_view.this_expr_replace_map.get(&this_expr.node_id())
        {
          match kind {
            ThisExprReplaceKind::Exports => {
              if let Some(this_name) = self.cjs_this_name() {
                *expr = Expression::new_id_ref_expr(SPAN, this_name, self);
              }
            }
            ThisExprReplaceKind::Context if self.ctx.options.context.is_empty() => {
              *expr = ast::Expression::new_void_0(SPAN, self);
            }
            ThisExprReplaceKind::Context => {
              *expr = Expression::new_id_ref_expr(SPAN, self.ctx.options.context.as_str(), self);
            }
          }
        }
      }
      ast::Expression::ImportMeta(import_meta) => {
        if !self.ctx.options.format.keep_esm_import_export_syntax() {
          self.record_surviving_import_meta(import_meta.span, EmptyImportMetaKind::Plain);
          *expr = ast::Expression::new_object_expression(SPAN, [], self);
        }
      }
      ast::Expression::ChainExpression(_) => {
        // Try inline as enum access first (`E?.x` → literal). Enum bindings are
        // always defined (the IIFE produces `{}`, never null/undefined), so `?.`
        // is equivalent to `.` here.
        if self.ctx.has_enum_inlining
          && let Some(new_expr) = self.try_inline_enum_access(expr)
        {
          *expr = new_expr;
          self.rewrite_import_meta_hot(expr);
          walk_js_mut::walk_expression(self, expr);
          return;
        }

        let ast::Expression::ChainExpression(chain_expr) = expr else { unreachable!() };
        // import.meta.hot?.accept()
        if let ast::ChainElement::CallExpression(call_expr) = &mut chain_expr.expression {
          self.rewrite_hot_accept_call_deps(call_expr);
          if let Some(new_callee) = self.try_rewrite_member_callee(&call_expr.callee) {
            call_expr.callee = new_callee;
          }
        }
        let chain_span = chain_expr.span;
        let chain_id = chain_expr.node_id();
        if let Some(new_expr) = chain_expr
          .expression
          .as_member_expression_mut()
          .and_then(|expr| self.try_rewrite_member_expr(expr))
        {
          rewritten_member = Some(chain_id);
          // If the rewritten expression contains optional member accesses (?.),
          // it must remain wrapped in a ChainExpression for valid JavaScript output.
          if has_optional_member_access(&new_expr) {
            match new_expr {
              ast::Expression::StaticMemberExpression(member) => {
                *expr = ast::Expression::new_chain_expression(
                  chain_span,
                  ast::ChainElement::StaticMemberExpression(member),
                  self,
                );
              }
              ast::Expression::ComputedMemberExpression(member) => {
                *expr = ast::Expression::new_chain_expression(
                  chain_span,
                  ast::ChainElement::ComputedMemberExpression(member),
                  self,
                );
              }
              _ => {
                *expr = new_expr;
              }
            }
          } else {
            *expr = new_expr;
          }
        }
      }
      _ => {
        // Try to inline enum member accesses (e.g., `Direction.Up` → `0`, `ns.c.x` → `"c"`)
        if self.ctx.has_enum_inlining {
          if let Some(new_expr) = self.try_inline_enum_access(expr) {
            *expr = new_expr;
            self.rewrite_import_meta_hot(expr);
            walk_js_mut::walk_expression(self, expr);
            return;
          }
        }
        if let Some(new_expr) =
          expr.as_member_expression().and_then(|expr| self.try_rewrite_member_expr(expr))
        {
          rewritten_member = Some(expr.node_id());
          *expr = new_expr;
          // After namespace rewriting (e.g., `ns.c` → `c`), the result may be
          // an enum member access that can be inlined.
          if self.ctx.has_enum_inlining {
            if let Some(inlined) = self.try_inline_enum_access(expr) {
              *expr = inlined;
            }
          }
        }
      }
    }
    self.rewrite_import_meta_hot(expr);

    walk_js_mut::walk_expression(self, expr);
    // After the walk, so it cannot resolve the replacement as the original access again.
    // See internal-docs/ast-mutation/implementation.md.
    if let Some(id) = rewritten_member {
      expr.set_node_id(id);
    }
  }

  /// The access evaluates the deferred module `x` first. When source member accesses survive
  /// rewriting (`obj.method`, `obj?.method`, `(void 0)?.method`, `null?.method`), the evaluation
  /// attaches below those surviving accesses so member calls keep `this` and optional chains keep
  /// short-circuiting, without walking into generated binding reads (`require_dep.read`,
  /// `import_source.read`) that would turn a chunk or CommonJS exports object into a call receiver.
  /// - ESM `x`: `(init_x(), obj).method` / `(init_x(), require_x.obj).method` when source member
  ///   accesses survive, or `(init_x(), <access>)` when resolution consumed the whole source chain.
  /// - CommonJS `x`: `(import_x || (import_x = __toESM(require_x()))).foo`. The import statement
  ///   declares `import_x` with no value. The first access assigns it, so that all accesses read
  ///   one namespace object. When the chain starts at `import_x`, the evaluation replaces that root;
  ///   when an inlined constant replaced `import_x`, the evaluation wraps the chain root as
  ///   `(<evaluate>, <root>).foo`. An access with no chain (`'foo' in ns`, a bare inlined export)
  ///   uses `(import_x || (import_x = __toESM(require_x())), <access>)`. For a shared bundled
  ///   module `import_x` holds the reader, so an `in` check needs its return value as the RHS.
  fn wrap_deferred_access(
    &self,
    expr: &mut ast::Expression<'ast>,
    prepared: PreparedDeferredAccess,
  ) {
    let (evaluate, cjs_namespace_name) = match prepared.access {
      DeferredAccess::Cjs(rec_idx) => {
        let Some((binding, shared)) = self.cjs_deferred_namespace_binding(rec_idx) else { return };
        let evaluate = if shared {
          let read = Expression::new_call_expression(SPAN, binding, None, [], false, self);
          if let ast::Expression::BinaryExpression(binary) = expr
            && binary.operator == ast::BinaryOperator::In
          {
            binary.right = read;
            return;
          }
          read
        } else {
          binding
        };
        let namespace_name =
          self.canonical_name_for(self.ctx.module.import_records[rec_idx].namespace_ref);
        (evaluate, Some(namespace_name))
      }
      DeferredAccess::Esm(target) => {
        // A module without a wrapper has no visible evaluation, for example a JSON module.
        if self
          .ctx
          .order_wrap_state
          .esm_init_target(target, &self.ctx.linking_infos[target])
          .is_none()
        {
          return;
        }
        (self.deferred_init_call_expr(target), None)
      }
    };
    let target = match member_chain_target(expr, prepared.surviving_props) {
      Some(root) => {
        if let Some(namespace_name) = cjs_namespace_name
          && matches!(root, ast::Expression::Identifier(ident) if ident.name == namespace_name)
        {
          *root = ast::Expression::new_parenthesized_expression(SPAN, evaluate, self);
          return;
        }
        root
      }
      None => expr,
    };
    let access = target.take_in(self);
    *target = ast::Expression::new_parenthesized_expression(
      SPAN,
      ast::Expression::new_sequence_expression(
        SPAN,
        allocator::Vec::from_array_in([evaluate, access], self),
        self,
      ),
      self,
    );
  }

  /// Checks if `expr` is a recorded deferred namespace write or delete.
  #[cold]
  #[inline(never)]
  fn prepare_deferred_write(&self, expr: &ast::Expression<'ast>) -> Option<PreparedDeferredWrite> {
    let writes = &self.ctx.linking_info.deferred_namespace_writes;
    match expr {
      ast::Expression::AssignmentExpression(assign_expr) => {
        let node_id = assign_expr.left.as_member_expression()?.node_id();
        (writes.get(&node_id) == Some(&MemberExprWriteKind::Assign)).then_some(
          if assign_expr.operator.is_logical() {
            PreparedDeferredWrite::LogicalAssign(node_id)
          } else {
            PreparedDeferredWrite::AssignOrUpdate(node_id)
          },
        )
      }
      ast::Expression::UpdateExpression(update_expr) => {
        let node_id = update_expr.argument.as_member_expression()?.node_id();
        (writes.get(&node_id) == Some(&MemberExprWriteKind::Assign))
          .then_some(PreparedDeferredWrite::AssignOrUpdate(node_id))
      }
      ast::Expression::UnaryExpression(unary_expr)
        if unary_expr.operator == ast::UnaryOperator::Delete =>
      {
        let node_id = match &unary_expr.argument {
          ast::Expression::ChainExpression(chain_expr) => {
            chain_expr.expression.as_member_expression()?.node_id()
          }
          argument => argument.as_member_expression()?.node_id(),
        };
        (writes.get(&node_id) == Some(&MemberExprWriteKind::Delete))
          .then_some(PreparedDeferredWrite::Delete)
      }
      _ => None,
    }
  }

  /// `throw new TypeError("Cannot modify a module namespace object");` (reserved in `renamer.rs`).
  fn throw_assign_to_import_stmt(&self) -> Statement<'ast> {
    let error = Expression::new_new_expression(
      SPAN,
      Expression::new_identifier(SPAN, "TypeError", self),
      None,
      [ast::Argument::new_string_literal(
        SPAN,
        "Cannot modify a module namespace object",
        None,
        self,
      )],
      self,
    );
    Statement::new_throw_statement(SPAN, error, self)
  }

  /// `() => { throw new TypeError("Cannot modify a module namespace object"); }`.
  fn throw_assign_to_import_arrow(&self) -> Expression<'ast> {
    let body = ast::FunctionBody::boxed(SPAN, [], [self.throw_assign_to_import_stmt()], self);
    Expression::new_arrow_function_expression(
      SPAN,
      false,
      None,
      ast::FormalParameters::boxed(
        SPAN,
        ast::FormalParameterKind::ArrowFormalParameters,
        [],
        None,
        self,
      ),
      None,
      ast::ArrowFunctionBody::FunctionBody(body),
      self,
    )
  }

  /// `(() => { throw new TypeError("Cannot modify a module namespace object"); })()`.
  fn throw_assign_to_import_expr(&self) -> Expression<'ast> {
    Expression::new_call_expression(
      SPAN,
      self.throw_assign_to_import_arrow(),
      None,
      [],
      false,
      self,
    )
  }

  /// `new Proxy(target, { __proto__: null, set: () => { throw new TypeError(...); } })` (both
  /// `Proxy` and `TypeError` are reserved in `renamer.rs`). Preserves write-time `ToPropertyKey`
  /// coercion on computed destructuring/`for-in`/`for-of` targets and computed logical assignments
  /// without inheriting traps from `Object.prototype`.
  /// See internal-docs/import-defer/implementation.md.
  #[cold]
  #[inline(never)]
  fn deferred_write_throwing_proxy(&self, target: Expression<'ast>) -> Expression<'ast> {
    let proto = ast::ObjectPropertyKind::new_object_property(
      SPAN,
      ast::PropertyKey::new_static_identifier(SPAN, "__proto__", self),
      Expression::new_null_literal(SPAN, self),
      false,
      self,
    );
    let trap = ast::ObjectPropertyKind::new_object_property(
      SPAN,
      ast::PropertyKey::new_static_identifier(SPAN, "set", self),
      self.throw_assign_to_import_arrow(),
      false,
      self,
    );
    let handler = Expression::new_object_expression(SPAN, [proto, trap], self);
    Expression::new_new_expression(
      SPAN,
      Expression::new_identifier(SPAN, "Proxy", self),
      None,
      [ast::Argument::from(target), ast::Argument::from(handler)],
      self,
    )
  }

  /// `{ set _(_) { throw new TypeError(...); } }._` for static destructuring and `for-in`/`for-of`
  /// targets. See internal-docs/import-defer/implementation.md.
  #[cold]
  #[inline(never)]
  fn deferred_write_setter_target(&self) -> SimpleAssignmentTarget<'ast> {
    let param = ast::FormalParameter::new(
      SPAN,
      [],
      BindingPattern::new_binding_identifier(SPAN, "_", self),
      None,
      None,
      false,
      None,
      false,
      false,
      self,
    );
    let params = ast::FormalParameters::boxed(
      SPAN,
      ast::FormalParameterKind::FormalParameter,
      [param],
      None,
      self,
    );
    let body = ast::FunctionBody::boxed(SPAN, [], [self.throw_assign_to_import_stmt()], self);
    let func = ast::Function::boxed(
      SPAN,
      ast::FunctionType::FunctionExpression,
      None,
      false,
      false,
      false,
      None,
      None,
      params,
      None,
      Some(body),
      self,
    );
    let setter = ast::ObjectPropertyKind::new_method_property(
      SPAN,
      ast::ObjectMethodKind::Set,
      ast::PropertyKey::new_static_identifier(SPAN, "_", self),
      func,
      self,
    );
    let obj = Expression::new_object_expression(SPAN, [setter], self);
    SimpleAssignmentTarget::new_static_member_expression(
      SPAN,
      obj,
      ast::IdentifierName::new(SPAN, "_", self),
      false,
      self,
    )
  }

  /// Wraps a recorded deferred namespace write/delete to throw `TypeError` in sloppy non-ESM
  /// output. See internal-docs/import-defer/implementation.md.
  #[cold]
  #[inline(never)]
  fn wrap_deferred_write(&self, expr: &mut ast::Expression<'ast>, write: PreparedDeferredWrite) {
    match write {
      PreparedDeferredWrite::AssignOrUpdate(_) => {
        let inner = expr.take_in(self);
        *expr = Expression::new_seq_in_parens(inner, self.throw_assign_to_import_expr(), self);
      }
      PreparedDeferredWrite::LogicalAssign(_) => {
        let ast::Expression::AssignmentExpression(assign_expr) = expr else {
          unreachable!("LogicalAssign must wrap an AssignmentExpression");
        };
        if let ast::AssignmentTarget::ComputedMemberExpression(computed) = &mut assign_expr.left {
          let target = computed.object.take_in(self);
          computed.object = self.deferred_write_throwing_proxy(target);
        } else {
          let rhs = assign_expr.right.take_in(self);
          assign_expr.right =
            Expression::new_seq_in_parens(rhs, self.throw_assign_to_import_expr(), self);
        }
      }
      PreparedDeferredWrite::Delete => {
        let inner = expr.take_in(self);
        *expr = Expression::new_logical_expression(
          SPAN,
          inner,
          ast::LogicalOperator::Or,
          self.throw_assign_to_import_expr(),
          self,
        );
      }
    }
  }
}

#[derive(Clone, Copy)]
enum PreparedDeferredWrite {
  AssignOrUpdate(oxc::syntax::node::NodeId),
  LogicalAssign(oxc::syntax::node::NodeId),
  Delete,
}

#[derive(Clone, Copy)]
struct PreparedDeferredAccess {
  access: DeferredAccess,
  surviving_props: usize,
}

fn has_member_object(expr: &ast::Expression<'_>) -> bool {
  match expr {
    ast::Expression::StaticMemberExpression(_) | ast::Expression::ComputedMemberExpression(_) => {
      true
    }
    ast::Expression::ChainExpression(chain) => matches!(
      chain.expression,
      ast::ChainElement::StaticMemberExpression(_) | ast::ChainElement::ComputedMemberExpression(_)
    ),
    _ => false,
  }
}

fn member_chain_depth(mut cur: &ast::Expression<'_>) -> usize {
  let mut depth = 0;
  loop {
    cur = match cur {
      ast::Expression::StaticMemberExpression(member) => &member.object,
      ast::Expression::ComputedMemberExpression(member) => &member.object,
      ast::Expression::ChainExpression(chain) => match &chain.expression {
        ast::ChainElement::StaticMemberExpression(member) => &member.object,
        ast::ChainElement::ComputedMemberExpression(member) => &member.object,
        _ => return depth,
      },
      _ => return depth,
    };
    depth += 1;
  }
}

/// Walks at most `surviving_props` surviving source member accesses down `expr` and returns the
/// object expression where the deferred evaluation should attach. Returns `None` when
/// `surviving_props == 0` (resolution consumed the whole source chain, so any remaining member
/// access is a generated binding read) or when `expr` is not a member chain.
fn member_chain_target<'a, 'ast>(
  mut cur: &'a mut ast::Expression<'ast>,
  surviving_props: usize,
) -> Option<&'a mut ast::Expression<'ast>> {
  if surviving_props == 0 || !has_member_object(cur) {
    return None;
  }
  for _ in 0..surviving_props {
    if !has_member_object(cur) {
      break;
    }
    cur = match cur {
      ast::Expression::StaticMemberExpression(member) => &mut member.object,
      ast::Expression::ComputedMemberExpression(member) => &mut member.object,
      ast::Expression::ChainExpression(chain) => match &mut chain.expression {
        ast::ChainElement::StaticMemberExpression(member) => &mut member.object,
        ast::ChainElement::ComputedMemberExpression(member) => &mut member.object,
        _ => unreachable!(),
      },
      _ => unreachable!(),
    };
  }
  Some(cur)
}
