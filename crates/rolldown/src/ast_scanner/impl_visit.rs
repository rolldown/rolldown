use oxc::{
  ast::{
    AstKind,
    ast::{
      self, BindingPattern, Declaration, Expression, IdentifierReference, JSXClosingElement,
      JSXElementName, JSXMemberExpressionObject, JSXOpeningElement,
    },
  },
  ast_visit::{VisitJs, walk_js},
  semantic::{NodeId, ScopeFlags, SymbolId},
  span::{GetSpan, Span},
};
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  ConstExportMeta, EcmaModuleAstUsage, EcmaViewMeta, ImportAttributes, ImportKind,
  ImportRecordMeta, LocalExport, MemberExprObjectReferencedType, MemberExprRef,
  MemberExprWriteKind, RUNTIME_MODULE_KEY, RolldownFileUrlReference, StmtEvalFlags, StmtInfoMeta,
  SymbolRefFlags, dynamic_import_usage::DynamicImportExportsUsage,
};
#[cfg(debug_assertions)]
use rolldown_ecmascript::ToSourceString;
use rolldown_ecmascript_utils::{ExpressionExt, is_top_level};
use rolldown_error::{BuildDiagnostic, EventKindSwitcher, InvalidImportAttributeKind};
use rolldown_std_utils::OptionExt;
use rolldown_utils::ecmascript::to_usv_str;

use crate::{ast_scanner::cjs_export_analyzer::CommonJsAstType, utils};

use super::{
  AstScanner, StmtInfoSource, UntranspiledSyntax,
  cjs_export_analyzer::{CjsFunction, CjsGlobalAssignmentType},
  early_var_reads::EarlyVarReads,
  stmt_eval_analyzer::StmtEvalAnalyzer,
  top_level_import_read::TopLevelReads,
};

impl<'me, 'ast: 'me> VisitJs<'ast> for AstScanner<'me, 'ast> {
  fn enter_scope(
    &mut self,
    flags: oxc::semantic::ScopeFlags,
    _scope_id: &std::cell::Cell<Option<oxc::semantic::ScopeId>>,
  ) {
    self.scope_stack.push(flags);
    self.is_top_level = is_top_level(&self.scope_stack);
  }

  fn leave_scope(&mut self) {
    self.scope_stack.pop();
    self.is_top_level = is_top_level(&self.scope_stack);
  }

  fn enter_node(&mut self, kind: oxc::ast::AstKind<'ast>) {
    self.visit_path.push(kind);
    if is_function_or_class(kind)
      && let Some(early_var_reads) = &self.early_var_reads
    {
      let outermost = (!early_var_reads.is_nested()).then(|| self.outermost_runs_at(kind));
      if let Some(early_var_reads) = &mut self.early_var_reads {
        early_var_reads.enter(outermost);
      }
    }
  }

  fn leave_node(&mut self, kind: oxc::ast::AstKind<'ast>) {
    self.visit_path.pop();
    if is_function_or_class(kind)
      && let Some(early_var_reads) = &mut self.early_var_reads
    {
      early_var_reads.leave();
    }
  }

  fn visit_program(&mut self, program: &ast::Program<'ast>) {
    self.enter_scope(
      {
        let mut flags = ScopeFlags::Top;
        if program.source_type.is_strict() || program.has_use_strict_directive() {
          flags |= ScopeFlags::StrictMode;
        }
        flags
      },
      &program.scope_id,
    );
    // Custom visit

    if self.immutable_ctx.options.is_strict_execution_order_enabled()
      && self.immutable_ctx.options.treeshake.is_some()
      && super::independent_init::has_independent_initialization(
        program,
        &self.result.symbol_ref_db.ast_scopes,
        self.immutable_ctx.options.keep_names,
      )
    {
      self.result.ecma_view_meta.insert(EcmaViewMeta::IndependentInitialization);
    }

    self.collect_side_effect_free_functions(program);

    let scoping = self.result.symbol_ref_db.scoping();
    if scoping
      .get_bindings(scoping.root_scope_id())
      .values()
      .any(|&symbol_id| scoping.symbol_flags(symbol_id).is_function_scoped_declaration())
    {
      self.early_var_reads = Some(EarlyVarReads::default());
    }

    // With a top-level `return`, a module is CommonJS unless it has an `export` declaration.
    let top_level_return_ends_module = !program
      .body
      .iter()
      .any(|stmt| stmt.as_module_declaration().is_some_and(ast::ModuleDeclaration::is_export));
    for (idx, stmt) in program.body.iter().enumerate() {
      let sources = StmtInfoSource::iter(stmt);
      if sources.len() > 1 {
        self.result.stmt_infos.record_multi_declaration(idx, sources.len());
      }
      for source in sources {
        self.scan_stmt_info(source, top_level_return_ends_module);
      }
    }

    if self.untranspiled_syntax.contains(UntranspiledSyntax::Jsx) {
      self
        .result
        .errors
        .push(BuildDiagnostic::untranspiled_syntax(self.immutable_ctx.id.to_string(), "JSX"));
    }

    self.result.hashbang_range = program.hashbang.as_ref().map(GetSpan::span);
    if self.immutable_ctx.options.checks.contains(EventKindSwitcher::ModuleLevelDirective) {
      for directive in &program.directives {
        if !directive.is_use_strict() {
          self.result.warnings.push(
            BuildDiagnostic::module_level_directive(
              self.immutable_ctx.id.to_string(),
              directive.directive.to_string(),
              self.immutable_ctx.source.clone(),
              directive.span,
            )
            .with_severity_warning(),
          );
        }
      }
    }
    self.result.directive_range = program.directives.iter().map(GetSpan::span).collect();
    // A reference that is still here was visited before its binding was declared, e.g. in a
    // closure above `const mod = await import('mod')`, so its usage is unknown.
    let info = &mut self.dynamic_import_usage_info;
    for reference_id in info.dynamic_import_binding_reference_id.drain() {
      let symbol_id = self.result.symbol_ref_db.scoping().get_reference(reference_id).symbol_id();
      if let Some(rec_idx) =
        symbol_id.and_then(|id| info.dynamic_import_binding_to_import_record_idx.get(&id))
      {
        info.dynamic_import_exports_usage.insert(*rec_idx, DynamicImportExportsUsage::Complete);
      }
    }
    self.result.dynamic_import_rec_exports_usage =
      std::mem::take(&mut self.dynamic_import_usage_info.dynamic_import_exports_usage);
    if self.result.ecma_view_meta.contains(EcmaViewMeta::Eval) {
      // if there exists `eval` in current module, assume all dynamic import are completely used;
      for usage in self.result.dynamic_import_rec_exports_usage.values_mut() {
        *usage = DynamicImportExportsUsage::Complete;
      }
    }

    if !self.result.dynamic_import_rec_exports_usage.is_empty()
      && self.result.symbol_ref_db.scoping().root_scope_flags().contains_direct_eval()
    {
      for &rec_idx in self.result.dynamic_import_rec_exports_usage.keys() {
        self.result.import_records[rec_idx]
          .meta
          .insert(ImportRecordMeta::DynamicImportNamespaceUncertain);
      }
    }

    // Check if dynamic import record is a pure dynamic import
    for (rec_idx, usage) in &self.result.dynamic_import_rec_exports_usage {
      if matches!(usage, DynamicImportExportsUsage::Partial(set) if set.is_empty()) {
        self.result.import_records[*rec_idx].meta.insert(ImportRecordMeta::PureDynamicImport);
      }
    }

    // check if the module is a reexport cjs module e.g.
    // module.exports = require('a');
    // normalize ast usage flag
    if self.result.ast_usage.contains(EcmaModuleAstUsage::ModuleRef)
      || !self.result.ast_usage.contains(EcmaModuleAstUsage::ExportsRef)
    {
      self.result.ast_usage.remove(EcmaModuleAstUsage::AllStaticExportPropertyAccess);
    }
    self.leave_scope();
  }

  fn visit_binding_identifier(&mut self, ident: &ast::BindingIdentifier) {
    let symbol_id = ident.symbol_id.get().unpack();
    if self.is_root_symbol(symbol_id) {
      self.declare_normal_symbol_ref(symbol_id);
    } else if let Some(var_id) = self.result.symbol_ref_db.scoping().catch_var_binding(symbol_id)
      && self.is_root_symbol(var_id)
    {
      self.declare_normal_symbol_ref(var_id);
    }
  }

  fn visit_for_of_statement(&mut self, it: &ast::ForOfStatement<'ast>) {
    if it.r#await && self.is_valid_tla_scope() {
      self.handle_top_level_await(it.span());
    }
    walk_js::walk_for_of_statement(self, it);
  }

  fn visit_await_expression(&mut self, it: &ast::AwaitExpression<'ast>) {
    if self.is_valid_tla_scope() {
      self.handle_top_level_await(it.span());
    }
    walk_js::walk_await_expression(self, it);
  }

  fn visit_identifier_reference(&mut self, ident: &IdentifierReference) {
    self.process_identifier_ref_by_scope(ident);
    self.try_diagnostic_forbid_const_assign(ident);
    self.update_dynamic_import_binding_usage_info(ident);
    self.record_root_binding_ref(ident);
    self.record_root_write(ident);
  }

  fn visit_statement(&mut self, stmt: &ast::Statement<'ast>) {
    if let Some(decl) = stmt.as_module_declaration() {
      self.scan_module_decl(decl);
    }
    walk_js::walk_statement(self, stmt);
  }

  fn visit_return_statement(&mut self, stmt: &ast::ReturnStatement<'ast>) {
    // Top-level return statements are only valid in CommonJS modules
    if self.is_top_level {
      self.result.ast_usage.insert(EcmaModuleAstUsage::TopLevelReturn);
    }
    walk_js::walk_return_statement(self, stmt);
  }

  fn visit_import_expression(&mut self, expr: &ast::ImportExpression<'ast>) {
    // If a `ImportExpression` is ignored by `/* @vite-ignore */` comment, we should not treat it as a dynamic import
    if !self.is_import_expr_ignored_by_comment(expr)
      && let Some(request) = expr.source.as_static_module_request()
    {
      let is_source_phase = matches!(expr.phase, Some(ast::ImportPhase::Source));
      let import_rec_idx = self.add_import_record(
        &request,
        ImportKind::DynamicImport,
        expr.source.span(),
        expr.span,
        {
          let mut meta = ImportRecordMeta::empty();
          meta.set(ImportRecordMeta::IsTopLevel, self.is_root_scope());
          meta.set(ImportRecordMeta::IsUnspannedImport, expr.source.span().is_empty());
          meta.set(ImportRecordMeta::InTryCatchBlock, self.in_side_try_catch_block());
          // The pre-processor keeps the phase only when `experimental.importDefer` is on.
          meta
            .set(ImportRecordMeta::DeferPhase, matches!(expr.phase, Some(ast::ImportPhase::Defer)));
          meta.set(ImportRecordMeta::SourcePhase, is_source_phase);
          meta
        },
        Some(expr.node_id()),
      );
      if let Some(options) = &expr.options {
        self.result.import_records[import_rec_idx].attributes =
          self.import_attributes_from_import_options(options);
      }
      if is_source_phase {
        self.init_source_phase_dynamic_import_usage_info(import_rec_idx);
      } else {
        self.init_dynamic_import_binding_usage_info(import_rec_idx);
      }
      self.result.imports.insert(expr.node_id(), import_rec_idx);
    } else {
      // No import record - either @vite-ignore or non-static dynamic import
      self.current_stmt_info.meta.insert(StmtInfoMeta::NonStaticDynamicImport);
      if let Some(Expression::ObjectExpression(options)) = &expr.options
        && last_import_option(options, "with").is_none()
        && let Some((key, _)) = last_import_option(options, "assert")
      {
        self.warn_deprecated_import_assertion(key.span());
      }
    }
    walk_js::walk_import_expression(self, expr);
  }

  fn visit_assignment_expression(&mut self, node: &ast::AssignmentExpression<'ast>) {
    if let Some(member_expr) = node.left.as_member_expression() {
      match member_expr.object() {
        Expression::Identifier(id) => {
          if id.name == "module"
            && member_expr.static_property_name().is_some_and(|name| name == "exports")
            && self.is_global_identifier_reference(id)
          {
            self.cjs.module_ident.get_or_insert(Span::new(id.span.start, id.span.start + 6));
            // `module.exports = <value>` replaces the entire exports object,
            // so all prior `exports.xxx` constants are stale.
            self.cjs.has_unknown_writes = true;
          }
          if id.name == "exports" && self.is_global_identifier_reference(id) {
            self.cjs.exports_ident.get_or_insert(Span::new(id.span.start, id.span.start + 7));
            // Rolldown stores export names as UTF-8, so a name with a lone surrogate is treated
            // like a computed one.
            if let Some((span, export_name)) = member_expr
              .static_property_info()
              .and_then(|(span, name)| Some((span, name.as_str()?)))
            {
              // `exports.test = ...`
              if id.span.source_text(self.immutable_ctx.source) == "exports"
                && let Some(name) = self.literal_cjs_export(node)
              {
                self.result.cjs_literal_export_names.insert(name);
              }
              let exported_symbol =
                self.result.symbol_ref_db.create_facade_root_symbol_ref(export_name);

              self.declare_link_only_symbol_ref(exported_symbol.symbol);

              let assign = node.operator == ast::AssignmentOperator::Assign;
              let unconditional = assign && self.is_unconditional_module_level_expr();
              if unconditional
                && let Some(value) = self.extract_constant_value_from_expr(Some(&node.right))
              {
                self.add_constant_symbol(exported_symbol.symbol, ConstExportMeta::new(value, true));
              }
              // A conditional function can keep siblings alive, but cannot prove
              // that a named import always calls this particular function.
              let export = unconditional.then_some(exported_symbol);
              self.record_cjs_exported_value(export, node, unconditional);

              self
                .result
                .commonjs_exports
                .entry(export_name.into())
                .or_default()
                .push(LocalExport { referenced: exported_symbol, span, came_from_commonjs: true });
            }
          }
        }
        // `module.exports.test` (and `module['exports'].test`) is also considered as commonjs keyword
        object
          if let Some(module_exports) = object.as_member_expression()
            && let Expression::Identifier(id) = module_exports.object()
            && id.name == "module"
            && module_exports.static_property_name().is_some_and(|name| name == "exports")
            && self.is_global_identifier_reference(id) =>
        {
          self.cjs.module_ident.get_or_insert(Span::new(id.span.start, id.span.start + 6));
          if let ast::MemberExpression::StaticMemberExpression(module_exports) = module_exports
            && id.span.source_text(self.immutable_ctx.source) == "module"
            && module_exports.span.start == id.span.start
            && module_exports.property.span.source_text(self.immutable_ctx.source) == "exports"
            && let Some(name) = self.literal_cjs_export(node)
          {
            self.result.cjs_literal_export_names.insert(name);
          }
          let unconditional = node.operator == ast::AssignmentOperator::Assign
            && self.is_unconditional_module_level_expr();
          self.record_cjs_exported_value(None, node, unconditional);
        }
        _ => {}
      }
    }

    walk_js::walk_assignment_expression(self, node);
  }

  fn visit_new_expression(&mut self, it: &ast::NewExpression<'ast>) {
    if self.immutable_ctx.flat_options.resolve_new_url_to_asset_enabled() {
      self.handle_new_url_with_string_literal_and_import_meta_url(it);
    }
    walk_js::walk_new_expression(self, it);
  }

  /// Records `import.meta.ROLLDOWN_FILE_URL_<referenceId>` for the `resolveFileUrl` hook.
  ///
  /// Deliberately not folded into `visit_import_meta`: that method returns early when
  /// `keep_esm_import_export_syntax()` is set, but `ROLLDOWN_FILE_URL_` is rewritten
  /// regardless of that option.
  ///
  /// Returning keeps the inner `import.meta` from setting `ImportMeta`, so inline common chunks can
  /// copy the module: each copy gets its own replacement, resolved for the file that prints it.
  fn visit_member_expression(&mut self, it: &ast::MemberExpression<'ast>) {
    if it.object().is_import_meta()
      && let Some(property_name) = it.static_property_name().and_then(JSStr::as_str)
      && let Some(file_url) = utils::file_url::strip_file_url_prefix(property_name)
    {
      self.result.rolldown_file_url_references.push(RolldownFileUrlReference {
        node_id: it.node_id(),
        stmt_info_idx: self.current_stmt_idx,
        reference_id: CompactStr::from(file_url.reference_id),
        url_id: file_url.url_id.map(CompactStr::from),
      });
      return;
    }
    walk_js::walk_member_expression(self, it);
  }
  fn visit_this_expression(&mut self, it: &ast::ThisExpression) {
    if self.is_this_nested() {
      self.last_nested_this_stmt_idx = Some(self.current_stmt_idx);
    } else {
      self.top_level_this_expr_set.insert(it.node_id());
    }
    if self.cjs.global_exports_ref_count != 0 {
      self.record_cjs_this_usage(it);
    }
    walk_js::walk_this_expression(self, it);
  }

  fn visit_class_element(&mut self, it: &ast::ClassElement<'ast>) {
    let pre_is_nested_this_inside_class = self.is_nested_this_inside_class;
    self.is_nested_this_inside_class = true;
    walk_js::walk_class_element(self, it);
    self.is_nested_this_inside_class = pre_is_nested_this_inside_class;
  }

  fn visit_property_key(&mut self, it: &ast::PropertyKey<'ast>) {
    let pre_is_nested_this_inside_class = self.is_nested_this_inside_class;
    if let Some(AstKind::ClassBody(_)) = self.visit_path.iter().rev().nth(1) {
      self.is_nested_this_inside_class = false;
    }
    walk_js::walk_property_key(self, it);
    self.is_nested_this_inside_class = pre_is_nested_this_inside_class;
  }

  fn visit_variable_declaration(&mut self, decl: &ast::VariableDeclaration<'ast>) {
    // `await using x = …` awaits when the enclosing scope is exited, without any
    // `AwaitExpression` node, so at module scope it is a top-level await (like `for await`).
    if decl.kind == ast::VariableDeclarationKind::AwaitUsing && self.is_valid_tla_scope() {
      self.handle_top_level_await(decl.span());
    }
    walk_js::walk_variable_declaration(self, decl);
  }

  fn visit_variable_declarator(&mut self, decl: &ast::VariableDeclarator<'ast>) {
    // A nested `var` can also declare a root binding, but its initializer can be skipped.
    let declaration = match *self.visit_path.as_slice() {
      [AstKind::ExportDeclaration(export), AstKind::VariableDeclaration(var)] => {
        self.set_esm_export_keyword(Span::new(export.span.start, export.span.start + 6));
        self.scan_export_declarator(decl);
        var
      }
      [AstKind::VariableDeclaration(var)] => var,
      _ => return walk_js::walk_variable_declarator(self, decl),
    };
    if declaration.kind == ast::VariableDeclarationKind::AwaitUsing {
      self.handle_top_level_await(declaration.span);
    }
    if let BindingPattern::BindingIdentifier(binding) = &decl.id {
      if declaration.kind == ast::VariableDeclarationKind::Var
        && let Some(early_var_reads) = &mut self.early_var_reads
      {
        early_var_reads.add_var_declarator(binding.symbol_id(), decl.span.end);
      }
      if let Some(value) = self.extract_constant_value_from_expr(decl.init.as_ref()) {
        self.add_constant_symbol(binding.symbol_id(), ConstExportMeta::new(value, false));
      }
    }
    walk_js::walk_variable_declarator(self, decl);
  }

  fn visit_declaration(&mut self, it: &ast::Declaration<'ast>) {
    match it {
      Declaration::FunctionDeclaration(function) => {
        self.visit_function_decl(function, ScopeFlags::Function);
      }
      Declaration::ClassDeclaration(class) => {
        self.visit_class_decl(class);
      }
      _ => {
        walk_js::walk_declaration(self, it);
      }
    }
  }

  fn visit_expression(&mut self, it: &Expression<'ast>) {
    // Exactly the expressions `rewrite_import_meta_hot` rewrites. Returning keeps the inner
    // `import.meta` from setting `ImportMeta`; the expression has nothing else to scan.
    if it.is_import_meta_hot() && self.immutable_ctx.options.is_dev_mode_enabled() {
      return;
    }
    if matches!(it, Expression::ImportMeta(_)) {
      self.current_stmt_info.meta.insert(StmtInfoMeta::ImportMeta);
    }
    if matches!(
      it,
      Expression::ArrowFunctionExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ClassExpression(_)
    ) && (self.is_root_scope()
      || self.immutable_ctx.options.keep_names
        && it.is_anonymous_function_definition()
        && matches!(
          self.visit_path.as_slice(),
          [.., parent, AstKind::VariableDeclaration(var_decl), AstKind::VariableDeclarator(decl)]
            if decl.id.is_binding_identifier()
              && !matches!(parent, AstKind::ForStatement(for_stmt) if matches!(
                &for_stmt.init,
                Some(ast::ForStatementInit::VariableDeclaration(init)) if init.span == var_decl.span
              ))
        ))
    {
      self.current_stmt_info.meta.insert(StmtInfoMeta::KeepNamesType);
    }
    walk_js::walk_expression(self, it);
  }

  fn visit_object_method_property(&mut self, it: &ast::ObjectMethodProperty<'ast>) {
    if self.is_root_scope() {
      self.current_stmt_info.meta.insert(StmtInfoMeta::KeepNamesType);
    }
    walk_js::walk_object_method_property(self, it);
  }

  // --- Outermost JSX visitor overrides ---

  fn visit_jsx_element(&mut self, it: &ast::JSXElement<'ast>) {
    if self.immutable_ctx.flat_options.jsx_preserve() {
      walk_js::walk_jsx_element(self, it);
    } else {
      self.untranspiled_syntax |= UntranspiledSyntax::Jsx;
    }
  }

  fn visit_jsx_fragment(&mut self, it: &ast::JSXFragment<'ast>) {
    if self.immutable_ctx.flat_options.jsx_preserve() {
      walk_js::walk_jsx_fragment(self, it);
    } else {
      self.untranspiled_syntax |= UntranspiledSyntax::Jsx;
    }
  }

  fn visit_call_expression(&mut self, it: &ast::CallExpression<'ast>) {
    self.try_extract_hmr_info_from_hot_accept_call(it);
    walk_js::walk_call_expression(self, it);
  }

  fn visit_jsx_opening_element(&mut self, it: &JSXOpeningElement<'ast>) {
    self.visit_jsx_opening_element_for_jsx_preserve(it);
    walk_js::walk_jsx_opening_element(self, it);
  }

  fn visit_jsx_closing_element(&mut self, it: &JSXClosingElement<'ast>) {
    self.visit_jsx_closing_element_for_jsx_preserve(it);
    walk_js::walk_jsx_closing_element(self, it);
  }

  fn visit_export_default_declaration_kind(
    &mut self,
    it: &ast::ExportDefaultDeclarationKind<'ast>,
  ) {
    match it {
      ast::ExportDefaultDeclarationKind::FunctionDeclaration(func) => {
        self.visit_function_decl(func, ScopeFlags::Function);
      }
      ast::ExportDefaultDeclarationKind::ClassDeclaration(class) => {
        self.visit_class_decl(class);
      }
      _ => walk_js::walk_export_default_declaration_kind(self, it),
    }
  }
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  fn scan_stmt_info(&mut self, stmt: StmtInfoSource<'_, 'ast>, top_level_return_ends_module: bool) {
    self.current_stmt_idx = self.result.stmt_infos.next_idx();
    self.current_stmt_start = match stmt {
      StmtInfoSource::Statement(stmt) => stmt.span().start,
      StmtInfoSource::Declarator { declarator, .. } => declarator.span.start,
    };
    let analyzer = StmtEvalAnalyzer::new(
      &self.result.symbol_ref_db.ast_scopes,
      self.immutable_ctx.flat_options,
      self.immutable_ctx.options,
      None,
      Some(&self.namespace_object_symbol_ids),
      // Constants that earlier statements declared. The map grows in statement order, so no read
      // precedes its declaration.
      Some(&self.result.constant_export_map),
    )
    .with_top_level_return_ends_module(top_level_return_ends_module);
    let mut stmt_eval_facts = analyzer.analyze_stmt(stmt);
    // `ExecutionOrderSensitive` is read outside the wrap planner too — it gates which leaf
    // modules `sort_chunk_modules` may sort by id — so it has to mean the same thing in every
    // strict plan. Collecting the reasons only for the selective plan left the default weaker.
    if self.immutable_ctx.options.is_strict_execution_order_enabled()
      && !self.result.ecma_view_meta.contains(EcmaViewMeta::ExecutionOrderSensitive)
      && !stmt_eval_facts.is_order_sensitive()
    {
      analyzer.add_top_level_eager_order_reasons(stmt, &mut stmt_eval_facts);
    }
    self.current_stmt_info.eval_flags = stmt_eval_facts.tree_shaking_flags();
    // A property read of a deferred namespace evaluates the deferred module, so it is not a pure
    // read. `eval_flags` keeps the result of an eager import. A build that keeps the deferral
    // uses the saved result. See `EcmaView::import_defer_scan`.
    if !self.deferred_namespace_symbol_ids.is_empty() {
      let deferred_flags = analyzer
        .with_deferred_namespaces(&self.deferred_namespace_symbol_ids)
        .analyze_stmt(stmt)
        .tree_shaking_flags();
      if deferred_flags != self.current_stmt_info.eval_flags {
        let stmt_idx = self.current_stmt_idx;
        self
          .result
          .import_defer_scan
          .get_or_insert_default()
          .eval_flags
          .push((stmt_idx, deferred_flags));
      }
    }

    #[cfg(debug_assertions)]
    {
      self.current_stmt_info.debug_label = Some(match stmt {
        StmtInfoSource::Statement(stmt) => stmt.to_source_string(),
        StmtInfoSource::Declarator { declarator, .. } => declarator.to_source_string(),
      });
    }

    stmt.visit(self);
    if self.last_nested_this_stmt_idx != Some(self.current_stmt_idx) {
      self.mark_functions_never_reading_this(stmt);
    }
    if self.cjs.global_exports_ref_count != 0 {
      self.record_cjs_binding(stmt);
    }

    let strict = self.immutable_ctx.options.is_strict_execution_order_enabled();
    let meta = self.result.ecma_view_meta;
    let need_import_read = if strict {
      !meta.contains(EcmaViewMeta::TopLevelImportRead)
    } else {
      !stmt_eval_facts.is_order_sensitive() && !meta.contains(EcmaViewMeta::ExecutionOrderSensitive)
    };
    let db = &mut self.result.symbol_ref_db;
    let reads = TopLevelReads::detect(db.ast_scopes.scoping(), stmt, need_import_read);
    if !reads.tdz.is_empty() {
      for symbol in reads.tdz {
        db.flags.entry(symbol).or_default().insert(SymbolRefFlags::ReadBeforeAssigned);
      }
      self.current_stmt_info.meta.insert(StmtInfoMeta::MayReadUninitializedBinding);
      self.current_stmt_info.eval_flags.insert(StmtEvalFlags::UnknownSideEffect);
      self
        .result
        .ecma_view_meta
        .insert(EcmaViewMeta::MayReadUninitializedBinding | EcmaViewMeta::ExecutionOrderSensitive);
    }
    if stmt_eval_facts.is_order_sensitive() || reads.reads_import {
      self.result.ecma_view_meta.insert(EcmaViewMeta::ExecutionOrderSensitive);
    }
    if strict && reads.reads_import {
      self.result.ecma_view_meta.insert(EcmaViewMeta::TopLevelImportRead);
    }
    self.result.stmt_infos.add_stmt_info(std::mem::take(&mut self.current_stmt_info));
  }

  fn handle_top_level_await(&mut self, span: Span) {
    if !self.immutable_ctx.flat_options.keep_esm_import_export_syntax() {
      self.result.errors.push(BuildDiagnostic::invalid_tla_format(
        self.immutable_ctx.id.as_arc_str().clone(),
        self.immutable_ctx.source.clone(),
        span,
        self.immutable_ctx.options.format.as_str().into(),
      ));
    }
    self.result.ast_usage.insert(EcmaModuleAstUsage::TopLevelAwait);
    self.current_stmt_info.meta.insert(StmtInfoMeta::TopLevelAwait);
    if self.result.tla_keyword_span.is_none() {
      self.result.tla_keyword_span = Some(span);
    }
  }

  /// visit `Class` of declaration
  #[expect(clippy::unused_self)]
  pub fn get_class_id(&self, class: &ast::Class<'ast>) -> Option<SymbolId> {
    let id = class.id.as_ref()?;
    let symbol_id = *id.symbol_id.get().unpack_ref();
    Some(symbol_id)
  }

  fn record_cjs_exported_value(
    &mut self,
    export: Option<rolldown_common::SymbolRef>,
    node: &ast::AssignmentExpression<'ast>,
    unconditional: bool,
  ) {
    let assign = node.operator == ast::AssignmentOperator::Assign;
    let stmt = self.current_stmt_idx;
    // Both properties receive the same value in `exports.parse = exports.decode = decode`.
    let mut value = super::indirect_value(&node.right);
    while let Expression::AssignmentExpression(assign) = value
      && assign.operator == ast::AssignmentOperator::Assign
    {
      value = super::indirect_value(&assign.right);
    }
    let rhs = if unconditional { value } else { &node.right };
    if assign && self.is_top_level && value.is_function() {
      let target = CjsFunction::Inline(value.node_id());
      self.cjs.function_exports.push((export, stmt, target));
    } else if unconditional
      && let Expression::Identifier(id) = value
      && let Some(local) = self.resolve_symbol_from_reference(id)
    {
      self.cjs.function_exports.push((export, stmt, CjsFunction::Local(local)));
    } else if !self.is_non_callable_cjs_value(rhs) {
      self.cjs.function_exports.push((export, stmt, CjsFunction::Unknown));
    }
  }

  /// Returns whether the expression being visited runs whenever its module runs: no top-level
  /// `return` comes before it, and it is the expression of a module-level statement, nested only in
  /// sequences, parentheses and assignments that always evaluate their right side.
  fn is_unconditional_module_level_expr(&self) -> bool {
    self.is_unconditional_module_level_path(self.visit_path.len())
  }

  pub(super) fn is_unconditional_module_level_path(&self, end_idx: usize) -> bool {
    if self.result.ast_usage.contains(EcmaModuleAstUsage::TopLevelReturn) {
      return false;
    }
    let [AstKind::ExpressionStatement(_), rest @ ..] = &self.visit_path[..end_idx] else {
      return false;
    };
    rest.iter().all(|kind| match kind {
      AstKind::AssignmentExpression(assignment) => !assignment.operator.is_logical(),
      AstKind::SequenceExpression(_) | AstKind::ParenthesizedExpression(_) => true,
      _ => false,
    })
  }

  /// Records a reference to a root variable or function for finding `var`s read before their
  /// declarator runs. `export { x }` only forwards the binding.
  fn record_root_binding_ref(&mut self, ident_ref: &IdentifierReference) {
    if self.early_var_reads.is_none()
      || matches!(self.visit_path.last(), Some(AstKind::ExportSpecifier(_)))
    {
      return;
    }
    let Some(symbol_id) = self.resolve_symbol_from_reference(ident_ref) else {
      return;
    };
    let flags = self.result.symbol_ref_db.scoping().symbol_flags(symbol_id);
    if self.is_root_symbol(symbol_id)
      && (flags.is_variable() || flags.is_function())
      && let Some(early_var_reads) = &mut self.early_var_reads
    {
      early_var_reads.add_ref(symbol_id, ident_ref.span.start);
    }
  }

  fn process_global_cjs_identifier_ref(
    &mut self,
    ident_ref: &IdentifierReference,
    ty: CjsGlobalAssignmentType,
  ) {
    // A write to the binding can detach `exports` from `module.exports`, including
    // destructuring and loop targets. Property writes only read the binding.
    if self.result.symbol_ref_db.scoping().get_reference(ident_ref.reference_id()).is_write() {
      self.cjs.has_unknown_writes = true;
    }
    let v = self.commonjs_export_analyzer(ident_ref, ty);
    self.update_ast_usage_for_commonjs_export(v.as_ref());
    match ty {
      CjsGlobalAssignmentType::ModuleExportsAssignment => {
        self.result.ast_usage.insert(EcmaModuleAstUsage::ModuleRef);
        // `module.exports.test = ...` writes the same property as `exports.test = ...`.
        if let Some(CommonJsAstType::ExportsPropWrite(prop)) = v {
          self.cjs.named_exports_usage.entry(prop).or_default().write += 1;
        }
      }
      CjsGlobalAssignmentType::ExportsAssignment => {
        self.result.ast_usage.insert(EcmaModuleAstUsage::ExportsRef);
        match v {
          // Do nothing since we need to tree shake `exports.<prop>` access
          Some(CommonJsAstType::ExportsPropWrite(prop)) => {
            self.cjs.named_exports_usage.entry(prop).or_default().write += 1;
          }
          Some(CommonJsAstType::EsModuleFlag) => {
            // Object.defineProperty returns its target. Only a discarded result
            // rules out passing the exports object to a local caller.
            if let Some(AstKind::CallExpression(call)) = self.visit_path.last()
              && self.expr_result_is_unused(self.visit_path.len() - 1, call.node_id())
            {
              self.cjs.global_exports_ref_count -= 1;
            }
          }
          Some(CommonJsAstType::Reexport(_)) => {
            // This is only usd for `module.exports = require('mod')`
            // should only reached when `ident_ref` is `module`
            unreachable!()
          }
          Some(CommonJsAstType::ExportsRead) => {
            self.result.ast_usage.insert(EcmaModuleAstUsage::UnknownExportsRead);
          }
          None => {
            // With a member parent, this is a write to `exports.__esModule` that is not
            // `= true`, and `__esModule` is always bailed out.
            if self.try_extract_parent_static_member_expr_chain(1).is_none() {
              self.result.ast_usage.insert(EcmaModuleAstUsage::UnknownExportsRead);
            }
          }
        }
      }
    }
  }

  fn process_identifier_ref_by_scope(&mut self, ident_ref: &IdentifierReference) {
    match self.resolve_identifier_reference(ident_ref) {
      super::IdentifierReferenceKind::Global => {
        match ident_ref.name.as_str() {
          "module" => {
            self.process_global_cjs_identifier_ref(
              ident_ref,
              CjsGlobalAssignmentType::ModuleExportsAssignment,
            );
          }
          "exports" => {
            self.process_global_cjs_identifier_ref(
              ident_ref,
              CjsGlobalAssignmentType::ExportsAssignment,
            );
          }
          "require" => {
            let is_dummy_record = match self.visit_path.last() {
              Some(AstKind::CallExpression(call_expr))
                if call_expr.callee.node_id() == ident_ref.node_id() =>
              {
                !self.process_global_require_call(call_expr)
              }
              Some(_) => true,
              _ => false,
            };
            // should not replace require in `runtime` code
            if is_dummy_record
              && self.immutable_ctx.id.as_ref() != RUNTIME_MODULE_KEY
              && self.immutable_ctx.flat_options.should_call_runtime_require()
              && self
                .immutable_ctx
                .flat_options
                .polyfill_require_for_esm_format_with_node_platform()
            {
              self.current_stmt_info.meta.insert(StmtInfoMeta::HasDummyRecord);
              self.result.dummy_record_set.insert(ident_ref.node_id());
            }
          }
          _ => {}
        }
        self.process_global_identifier_ref_by_ancestor(ident_ref);
      }
      super::IdentifierReferenceKind::Root(root_symbol_id) => {
        let is_member_write = self.is_member_write_target(ident_ref);

        // if the identifier_reference is a NamedImport MemberExpr access, we store it as a `MemberExpr`
        // use this flag to avoid insert it as `Symbol` at the same time.
        let mut is_inserted_before = false;
        if let Some(named_import) = self.result.named_imports.get(&root_symbol_id) {
          let ty = match named_import.imported {
            rolldown_common::Specifier::Star => MemberExprObjectReferencedType::Namespace,
            rolldown_common::Specifier::Literal(ref compact_str)
              if compact_str.as_str() == "default" =>
            {
              MemberExprObjectReferencedType::Default
            }
            rolldown_common::Specifier::Literal(_) => MemberExprObjectReferencedType::Named,
          };
          let in_operator_key = if matches!(ty, MemberExprObjectReferencedType::Namespace) {
            self.try_extract_parent_in_operator_key()
          } else {
            None
          };
          if let Some((node_id, span, key)) = in_operator_key {
            is_inserted_before = true;
            self.result.namespace_in_checks.insert(node_id, key);
            self.add_member_expr_reference(MemberExprRef {
              object_ref: root_symbol_id,
              prop_and_span_list: vec![],
              node_id,
              span,
              object_ref_type: ty,
              reference_id: ident_ref.reference_id.get(),
              is_write: false,
              write_target: None,
              assigns_top_level_arrow: false,
              is_callee: false,
              value_escapes: false,
            });
          } else if let Some((node_id, span, props)) =
            // Record the whole chain for every import kind: a default or named import can resolve
            // to a namespace (`export * as default from`), and the link stage resolves and shims
            // missing exports through each nested namespace in the chain.
            self.try_extract_parent_static_member_expr_chain(usize::MAX)
          {
            if !span.is_unspanned() {
              is_inserted_before = true;

              // The chain holds the nearest ancestors, so its last prop is at this index.
              let chain_idx = self.visit_path.len() - props.len();
              if matches!(ty, MemberExprObjectReferencedType::Namespace)
                && props[0].name == "default"
                && (is_member_write
                  || (props.len() == 1 && self.has_computed_call(chain_idx, node_id)))
              {
                // `ns.default.a = value` and `ns.default[key]()` can both mutate the
                // raw exports object, invalidating subsequent `ns.xxx` reads.
                let symbol_ref_flags = root_symbol_id.flags_mut(&mut self.result.symbol_ref_db);
                *symbol_ref_flags |= SymbolRefFlags::HasComputedMemberWrite;
              }
              let (write_target, assigns_top_level_arrow) =
                self.record_member_chain_write(chain_idx, node_id);
              self.add_member_expr_reference(MemberExprRef {
                object_ref: root_symbol_id,
                prop_and_span_list: props,
                node_id,
                span,
                object_ref_type: ty,
                reference_id: ident_ref.reference_id.get(),
                // oxc does not flag `delete ns.a?.b` (oxc-project/oxc#27419).
                is_write: is_member_write || write_target.is_some(),
                write_target,
                assigns_top_level_arrow,
                is_callee: self.member_expr_is_called(chain_idx),
                value_escapes: !self.is_value_non_escaping(chain_idx, node_id),
              });
            }
          } else {
            if matches!(
              ty,
              MemberExprObjectReferencedType::Default | MemberExprObjectReferencedType::Namespace
            ) && (is_member_write
              || self.has_computed_call(self.visit_path.len(), ident_ref.node_id()))
            {
              // `cjs[key]()` can call a method installed at runtime and write any export.
              let symbol_ref_flags = root_symbol_id.flags_mut(&mut self.result.symbol_ref_db);
              *symbol_ref_flags |= SymbolRefFlags::HasComputedMemberWrite;
            }
            if let Some(member_idx) = self.visit_path.len().checked_sub(1)
              && let Some((computed_node_id, write_kind)) =
                self.parent_computed_member_write(member_idx, ident_ref.node_id())
            {
              self.result.deferred_computed_member_writes.get_or_insert_default().direct.push((
                root_symbol_id,
                computed_node_id,
                write_kind,
              ));
            }
          }
          if !is_inserted_before
            && !self.is_value_non_escaping(self.visit_path.len(), ident_ref.node_id())
          {
            let symbol_ref_flags = root_symbol_id.flags_mut(&mut self.result.symbol_ref_db);
            *symbol_ref_flags |= SymbolRefFlags::HasEscapingReference;
          }
        }
        if !is_inserted_before {
          self.add_referenced_symbol(root_symbol_id);
        }

        if is_member_write
          && !self.immutable_ctx.flat_options.property_write_side_effects()
          && self.is_top_level
        {
          // Since `0` is always namespace object stmt info
          self
            .result
            .stmt_infos
            .reference_stmt_for_symbol_id(self.current_stmt_idx, root_symbol_id);
        }

        self.check_import_assign(ident_ref, root_symbol_id.symbol);

        match (self.cur_class_decl, self.resolve_symbol_from_reference(ident_ref)) {
          (Some(cur_class_decl), Some(referenced_to)) if cur_class_decl == referenced_to => {
            self.result.self_referenced_class_decl_symbol_ids.insert(cur_class_decl);
          }
          _ => {}
        }

        // For JSX preserve mode, mark symbols used as JSX element names.
        // This flag ensures that after bundling, JSX element names whose canonical
        // name starts with lowercase get uppercased to remain valid component references.
        if self.immutable_ctx.flat_options.jsx_preserve()
          && self.visit_path.last().is_some_and(|ast_kind| {
            matches!(ast_kind, AstKind::JSXOpeningElement(_) | AstKind::JSXClosingElement(_))
          })
        {
          let symbol_ref_flags = root_symbol_id.flags_mut(&mut self.result.symbol_ref_db);
          *symbol_ref_flags |= SymbolRefFlags::MustStartWithCapitalLetterForJSX;
        }
      }
      super::IdentifierReferenceKind::Other => {}
    }
  }

  fn record_member_chain_write(
    &mut self,
    chain_idx: usize,
    node_id: NodeId,
  ) -> (Option<MemberExprWriteKind>, bool) {
    if let Some(parent_idx) = chain_idx.checked_sub(1)
      && let Some(computed_write) = self.parent_computed_member_write(parent_idx, node_id)
    {
      self
        .result
        .deferred_computed_member_writes
        .get_or_insert_default()
        .on_member_chain
        .insert(node_id, computed_write);
    }
    let write_target = self.member_expr_write_kind(chain_idx);
    // A class field initializer can be top-level but still have its own `this`.
    // An arrow there can capture the exports object returned by `super()`.
    let assigns_top_level_arrow = write_target.is_some()
      && self.is_top_level
      && matches!(self.visit_path[..chain_idx].last(), Some(AstKind::AssignmentExpression(assign))
        if assign.operator == ast::AssignmentOperator::Assign
          && matches!(assign.right, Expression::ArrowFunctionExpression(_)))
      && !self.is_this_nested();
    (write_target, assigns_top_level_arrow)
  }

  fn has_computed_call(&self, base_idx: usize, base_node_id: NodeId) -> bool {
    base_idx.checked_sub(1).is_some_and(|idx| {
      matches!(self.visit_path[idx], AstKind::ComputedMemberExpression(expr) if expr.object.node_id() == base_node_id)
        && self.member_expr_is_called(idx)
    })
  }

  /// Returns `(computed_node_id, write_kind)` if `visit_path[member_idx]` is a direct
  /// `ComputedMemberExpression` write/delete whose object is `base_node_id`.
  fn parent_computed_member_write(
    &self,
    member_idx: usize,
    base_node_id: NodeId,
  ) -> Option<(NodeId, MemberExprWriteKind)> {
    if !self.immutable_ctx.options.experimental.is_import_defer_enabled() {
      return None;
    }
    let AstKind::ComputedMemberExpression(computed) = self.visit_path.get(member_idx)? else {
      return None;
    };
    if computed.object.node_id() != base_node_id {
      return None;
    }
    Some((computed.node_id(), self.member_expr_write_kind(member_idx)?))
  }

  fn process_global_identifier_ref_by_ancestor(
    &mut self,
    ident_ref: &IdentifierReference,
  ) -> Option<()> {
    let parent = self.visit_path.last()?;
    if let AstKind::CallExpression(call_expr) = parent {
      if ident_ref.name == "eval"
        && !call_expr.optional
        && call_expr.callee.node_id() == ident_ref.node_id()
      {
        // TODO: esbuild track has_eval for each scope, this could reduce bailout range, and may
        // improve treeshaking performance. https://github.com/evanw/esbuild/blob/360d47230813e67d0312ad754cad2b6ee09b151b/internal/js_ast/js_ast.go#L1288-L1291
        self.result.ecma_view_meta.insert(EcmaViewMeta::Eval);
        self.result.warnings.push(
          BuildDiagnostic::eval(
            self.immutable_ctx.id.to_string(),
            self.immutable_ctx.source.clone(),
            ident_ref.span,
          )
          .with_severity_warning(),
        );
      }
    }
    None
  }

  /// Follow an expression's value through `self.visit_path[..parent_end_idx]` until an
  /// ancestor either consumes it or discards it.
  pub(super) fn expr_result_is_unused(&self, parent_end_idx: usize, mut child: NodeId) -> bool {
    for parent in self.visit_path[..parent_end_idx].iter().rev() {
      match parent {
        AstKind::ParenthesizedExpression(_) => {}
        AstKind::UnaryExpression(unary) if unary.operator == ast::UnaryOperator::Void => {
          return true;
        }
        AstKind::SequenceExpression(seq) => {
          if seq.expressions.last().is_some_and(|last| last.node_id() != child) {
            return true;
          }
        }
        AstKind::LogicalExpression(expr) if expr.right.node_id() == child => {}
        AstKind::ConditionalExpression(expr)
          if expr.consequent.node_id() == child || expr.alternate.node_id() == child => {}
        AstKind::ForStatement(stmt) => {
          return stmt
            .init
            .as_ref()
            .and_then(ast::ForStatementInit::as_expression)
            .is_some_and(|init| init.node_id() == child)
            || stmt.update.as_ref().is_some_and(|update| update.node_id() == child);
        }
        AstKind::ExpressionStatement(_) => return true,
        _ => return false,
      }
      child = parent.node_id();
    }
    false
  }

  /// Whether the value of `child` (whose strict ancestors are `self.visit_path[..parent_end_idx]`)
  /// is only tested, discarded, read through non-escaping property accesses, or forwarded via
  /// `export { x }` without being retained, passed out, or mutated through.
  pub(super) fn is_value_non_escaping(&self, parent_end_idx: usize, mut child: NodeId) -> bool {
    for (idx, parent) in self.visit_path[..parent_end_idx].iter().enumerate().rev() {
      match parent {
        AstKind::ParenthesizedExpression(_) | AstKind::ChainExpression(_) => {
          child = parent.node_id();
        }
        AstKind::ComputedMemberExpression(member)
          if member.object.node_id() == child
            && self.member_expr_write_kind(idx).is_none()
            && !self.member_expr_is_called(idx) =>
        {
          child = parent.node_id();
        }
        AstKind::StaticMemberExpression(member)
          if member.object.node_id() == child
            && self.member_expr_write_kind(idx).is_none()
            && !self.member_expr_is_called(idx) =>
        {
          child = parent.node_id();
        }
        AstKind::ExportSpecifier(_) | AstKind::ExpressionStatement(_) => return true,
        AstKind::UnaryExpression(unary) => {
          return matches!(
            unary.operator,
            ast::UnaryOperator::Void | ast::UnaryOperator::Typeof | ast::UnaryOperator::LogicalNot
          );
        }
        AstKind::BinaryExpression(binary) => {
          return match binary.operator {
            ast::BinaryOperator::In => binary.right.node_id() == child,
            ast::BinaryOperator::StrictEquality | ast::BinaryOperator::StrictInequality => true,
            _ => false,
          };
        }
        AstKind::LogicalExpression(logical) => {
          // A CommonJS exports object (or module namespace) is always truthy, so `obj && rhs`
          // evaluates to `rhs` rather than leaking `obj`. A falsy property read `obj[k] && rhs`
          // evaluates to a primitive rather than an object.
          if logical.operator == ast::LogicalOperator::And && logical.left.node_id() == child {
            return true;
          }
          child = parent.node_id();
        }
        AstKind::IfStatement(stmt) => return stmt.test.node_id() == child,
        AstKind::WhileStatement(stmt) => return stmt.test.node_id() == child,
        AstKind::DoWhileStatement(stmt) => return stmt.test.node_id() == child,
        AstKind::ForStatement(stmt) => {
          return stmt
            .init
            .as_ref()
            .and_then(ast::ForStatementInit::as_expression)
            .is_some_and(|init| init.node_id() == child)
            || stmt.test.as_ref().is_some_and(|test| test.node_id() == child)
            || stmt.update.as_ref().is_some_and(|update| update.node_id() == child);
        }
        AstKind::ConditionalExpression(cond) => {
          if cond.test.node_id() == child {
            return true;
          }
          child = parent.node_id();
        }
        AstKind::SequenceExpression(seq) => {
          if seq.expressions.last().is_some_and(|last| last.node_id() != child) {
            return true;
          }
          child = parent.node_id();
        }
        _ => return false,
      }
    }
    false
  }

  /// return `bool` represent if it is a global require call
  fn process_global_require_call(&mut self, expr: &ast::CallExpression<'ast>) -> bool {
    let (value, span) = match expr.arguments.first() {
      Some(ast::Argument::StringLiteral(request)) => (request.value, request.span),
      Some(ast::Argument::TemplateLiteral(request)) => match request.single_quasi() {
        Some(value) => (value, request.span),
        None => return false,
      },
      _ => return false,
    };
    let mut init_meta = if span.is_empty() {
      ImportRecordMeta::IsUnspannedImport
    } else if self.expr_result_is_unused(self.visit_path.len() - 1, expr.node_id()) {
      ImportRecordMeta::IsRequireUnused
    } else {
      ImportRecordMeta::empty()
    };
    let in_side_try_catch_block = self.in_side_try_catch_block();
    init_meta.set(ImportRecordMeta::InTryCatchBlock, in_side_try_catch_block);
    let id = self.add_import_record(
      &to_usv_str(value),
      ImportKind::Require,
      span,
      expr.span,
      init_meta,
      None,
    );
    self.result.imports.insert(expr.node_id(), id);
    true
  }

  /// For JSX preserve mode, mark the root identifier of JSXElementName::MemberExpression.
  /// Uses `UsedAsJSXMemberExprRoot` (not `MustStartWithCapitalLetterForJSX`) because
  /// member expressions like `<obj.Foo>` are valid JSX regardless of root casing.
  /// Only facade (generated) symbols need uppercasing (e.g. `import_react` → `Import_react`).
  fn mark_jsx_member_expression_root(&mut self, element_name: &JSXElementName<'ast>) {
    if !self.immutable_ctx.flat_options.jsx_preserve() {
      return;
    }

    // Only handle MemberExpression case. IdentifierReference case is handled
    // in visit_identifier_reference where the parent is JSXOpeningElement/JSXClosingElement.
    let JSXElementName::MemberExpression(member_expr) = element_name else {
      return;
    };

    // Get the root identifier of the member expression chain (e.g., `ns` in `<ns.Foo.Bar>`)
    let mut current = &member_expr.object;
    loop {
      match current {
        JSXMemberExpressionObject::IdentifierReference(ident_ref) => {
          if let Some(symbol_id) = self.resolve_symbol_from_reference(ident_ref) {
            if self.is_root_symbol(symbol_id) {
              let symbol_ref: rolldown_common::SymbolRef =
                (self.immutable_ctx.idx, symbol_id).into();
              let symbol_ref_flags = symbol_ref.flags_mut(&mut self.result.symbol_ref_db);
              *symbol_ref_flags |= SymbolRefFlags::UsedAsJSXMemberExprRoot;
            }
          }
          break;
        }
        JSXMemberExpressionObject::MemberExpression(nested_member) => {
          current = &nested_member.object;
        }
        JSXMemberExpressionObject::ThisExpression(_) => {
          break;
        }
      }
    }
  }
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  fn visit_jsx_opening_element_for_jsx_preserve(&mut self, elem: &JSXOpeningElement<'ast>) {
    self.mark_jsx_member_expression_root(&elem.name);
  }

  fn visit_jsx_closing_element_for_jsx_preserve(&mut self, elem: &JSXClosingElement<'ast>) {
    self.mark_jsx_member_expression_root(&elem.name);
  }

  /// `{ type: 'json' }` in `import('./data.json', { with: { type: 'json' } })`. Like Rollup, only
  /// statically known string attributes count. The legacy `assert` key is read like `with` and
  /// warns. Ignored options warn only with `experimental.importAttributes`.
  fn import_attributes_from_import_options(&mut self, options: &Expression) -> ImportAttributes {
    let Expression::ObjectExpression(options) = options else {
      self.warn_invalid_import_attribute(
        InvalidImportAttributeKind::DynamicImportOptions,
        options.span(),
      );
      return ImportAttributes::default();
    };
    let attributes = last_import_option(options, "with").or_else(|| {
      let assertion @ (key, _) = last_import_option(options, "assert")?;
      self.warn_deprecated_import_assertion(key.span());
      Some(assertion)
    });
    let Some((_, attributes)) = attributes else {
      return ImportAttributes::default();
    };
    let (with, span) = match attributes {
      ast::ObjectPropertyKind::ObjectProperty(property) => {
        let with = match &property.value {
          Expression::ObjectExpression(with) => Some(with),
          _ => None,
        };
        (with, property.value.span())
      }
      ast::ObjectPropertyKind::MethodProperty(method) => (None, method.value.span()),
      ast::ObjectPropertyKind::SpreadProperty(_) => unreachable!(),
    };
    let Some(with) = with else {
      self.warn_invalid_import_attribute(InvalidImportAttributeKind::DynamicImportOptions, span);
      return ImportAttributes::default();
    };
    // An object literal may repeat a key, and the later one wins, as in JS.
    ImportAttributes::from_entries(with.properties.iter().filter_map(|property| {
      let entry = match property {
        ast::ObjectPropertyKind::ObjectProperty(property) => match &property.value {
          // Lone surrogates become U+FFFD, like in a static `with` clause.
          Expression::StringLiteral(value) => property
            .key
            .literal_name()
            .map(|key| (CompactStr::from(to_usv_str(key.as_js_str())), to_usv_str(value.value))),
          _ => None,
        },
        ast::ObjectPropertyKind::MethodProperty(_) | ast::ObjectPropertyKind::SpreadProperty(_) => {
          None
        }
      };
      if entry.is_none() {
        self.warn_invalid_import_attribute(
          InvalidImportAttributeKind::DynamicImportAttribute,
          property.span(),
        );
      }
      entry
    }))
  }

  fn warn_deprecated_import_assertion(&mut self, span: Span) {
    let ctx = &self.immutable_ctx;
    if ctx.options.checks.contains(EventKindSwitcher::DeprecatedImportAssertion) {
      self.result.warnings.push(
        BuildDiagnostic::deprecated_import_assertion(ctx.id.to_string(), ctx.source.clone(), span)
          .with_severity_warning(),
      );
    }
  }

  fn warn_invalid_import_attribute(&mut self, kind: InvalidImportAttributeKind, span: Span) {
    let ctx = &self.immutable_ctx;
    if ctx.options.experimental.is_import_attributes_enabled()
      && ctx.options.checks.contains(EventKindSwitcher::InvalidImportAttribute)
    {
      self.result.warnings.push(
        BuildDiagnostic::invalid_import_attribute(
          ctx.id.to_string(),
          ctx.source.clone(),
          span,
          kind,
        )
        .with_severity_warning(),
      );
    }
  }
}

fn last_import_option<'a, 'ast>(
  options: &'a ast::ObjectExpression<'ast>,
  name: &str,
) -> Option<(&'a ast::PropertyKey<'ast>, &'a ast::ObjectPropertyKind<'ast>)> {
  options.properties.iter().rev().find_map(|property| {
    let key = property.key()?;
    key.is_specific_static_name(name).then_some((key, property))
  })
}

fn is_function_or_class(kind: AstKind) -> bool {
  matches!(kind, AstKind::Function(_) | AstKind::ArrowFunctionExpression(_) | AstKind::Class(_))
}
