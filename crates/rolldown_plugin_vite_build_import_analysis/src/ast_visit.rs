use oxc::allocator::{Allocator, GetAllocator};
use oxc::ast::builder::{AstBuilder, GetAstBuilder};
use oxc::{
  ast::ast::{
    BindingIdentifier, BindingPattern, Expression, ImportDeclarationSpecifier, ImportOrExportKind,
    ImportPhase, ModuleExportName, Statement, StringLiteral, VariableDeclaration,
  },
  ast_visit::{VisitJsMut, walk_js_mut},
  semantic::ScopeFlags,
  span::{GetSpan, SPAN, Span},
};
use rolldown_ecmascript_utils::BindingIdentifierFactoryExt as _;

use super::PRELOAD_HELPER_ID;

pub const PRELOAD_METHOD: &str = "__vitePreload";
pub const PRELOAD_THUNK_METHOD: &str = "__vitePreloadThunk";

#[expect(clippy::struct_excessive_bools)]
pub struct BuildImportAnalysisVisitor<'a> {
  pub ast_builder: AstBuilder<'a>,
  pub scope_stack: Vec<ScopeFlags>,
  pub insert_preload: bool,
  pub has_inserted_helper: bool,
  pub used_helpers: Vec<&'static str>,
  pub render_built_url: bool,
  pub is_relative_base: bool,
  pub is_modern: bool,
  pub keep_import_attributes: bool,
  pub import_defer_enabled: bool,
  pub preload_marker_module_id: String,
  pub preload_marker_index: u32,
}

impl<'a> VisitJsMut<'a> for BuildImportAnalysisVisitor<'a> {
  fn visit_program(&mut self, it: &mut oxc::ast::ast::Program<'a>) {
    walk_js_mut::walk_program(self, it);
    if !self.used_helpers.is_empty() && self.insert_preload && !self.has_inserted_helper {
      // Insert before any static `import defer` so an injected eager helper never follows a
      // deferred top-level-await import (which triggers whole-build fallback). When inserting at
      // index 0, preserve the original first statement's start offset so `oxc_transformer` still
      // sees file-level leading JSX pragmas before `program.body[0]`.
      let defer_import_pos = if self.import_defer_enabled {
        it.body.iter().position(|stmt| {
          matches!(
            stmt,
            Statement::ImportDeclaration(decl) if matches!(decl.phase, Some(ImportPhase::Defer))
          )
        })
      } else {
        None
      };
      let span = if defer_import_pos == Some(0) {
        it.body.first().map_or(SPAN, |stmt| Span::empty(stmt.span().start))
      } else {
        SPAN
      };
      let import_decl = Statement::new_import_declaration(
        span,
        Some(oxc::allocator::Vec::from_iter_in(
          self.used_helpers.iter().map(|&helper| {
            ImportDeclarationSpecifier::new_import_specifier(
              SPAN,
              ModuleExportName::new_identifier_name(SPAN, helper, self),
              BindingIdentifier::new_id(SPAN, helper, self),
              ImportOrExportKind::Value,
              self,
            )
          }),
          self,
        )),
        StringLiteral::new(SPAN, PRELOAD_HELPER_ID, None, self),
        None,
        None,
        ImportOrExportKind::Value,
        self,
      );
      if let Some(pos) = defer_import_pos {
        it.body.insert(pos, import_decl);
      } else {
        it.body.push(import_decl);
      }
    }
  }

  fn visit_expression(&mut self, expr: &mut Expression<'a>) {
    if self.insert_preload {
      let is_rewritten = match expr {
        Expression::CallExpression(_) => self.rewrite_call_expr(expr),
        Expression::StaticMemberExpression(expr) => self.rewrite_member_expr(expr),
        _ => self.rewrite_import_expr(expr),
      };
      if is_rewritten {
        return;
      }
    }
    walk_js_mut::walk_expression(self, expr);
  }

  fn visit_import_declaration(&mut self, it: &mut oxc::ast::ast::ImportDeclaration<'a>) {
    if !self.keep_import_attributes {
      it.with_clause.take();
    }
  }

  /// transform `const {foo} = await import('foo')`
  /// to `const {foo} = await __vitePreload(async () => { let foo; return {foo} = await import('foo'); }, ...)`
  fn visit_variable_declaration(&mut self, decl: &mut VariableDeclaration<'a>) {
    if self.insert_preload {
      for decl in &mut decl.declarations {
        if let BindingPattern::ObjectPattern(object_pat) = &decl.id
          && matches!(
            &decl.init,
            Some(Expression::AwaitExpression(expr)) if self.is_evaluation_import_with_static_specifier(&expr.argument)
          )
          && let Some(factory_pat) = self.factory_pattern(object_pat)
        {
          decl.init = Some(Expression::new_await_expression(
            SPAN,
            self.construct_vite_preload_call(factory_pat, decl.init.take().unwrap()),
            self,
          ));
        } else {
          walk_js_mut::walk_variable_declarator(self, decl);
        }
      }
      return;
    }
    walk_js_mut::walk_variable_declaration(self, decl);
  }

  fn visit_variable_declarator(&mut self, it: &mut oxc::ast::ast::VariableDeclarator<'a>) {
    // Only check if there needs to insert helper function
    if self.insert_preload && self.is_top_level() {
      if let BindingPattern::BindingIdentifier(id) = &it.id {
        self.has_inserted_helper = id.name == PRELOAD_METHOD;
      }
    }
    walk_js_mut::walk_variable_declarator(self, it);
  }

  fn enter_scope(
    &mut self,
    flags: ScopeFlags,
    _scope_id: &std::cell::Cell<Option<oxc::semantic::ScopeId>>,
  ) {
    self.scope_stack.push(flags);
  }

  fn leave_scope(&mut self) {
    self.scope_stack.pop();
  }
}

impl<'a> GetAstBuilder<'a> for BuildImportAnalysisVisitor<'a> {
  type Builder = AstBuilder<'a>;

  #[inline]
  fn builder(&self) -> &AstBuilder<'a> {
    &self.ast_builder
  }
}

impl<'a> GetAllocator<'a> for BuildImportAnalysisVisitor<'a> {
  #[inline]
  fn allocator(&self) -> &'a Allocator {
    self.ast_builder.allocator()
  }
}
