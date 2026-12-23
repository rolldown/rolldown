use oxc::{
  ast::{
    Comment,
    ast::{
      AssignmentTarget, Declaration, ExportDefaultDeclarationKind, Expression, Program, Statement,
    },
  },
  semantic::{NodeId, Scoping, Semantic, SemanticBuilder},
};

use crate::EcmaAst;

/// Returns a [`SemanticBuilder`] pre-configured for any `Scoping` that will be
/// passed to `Transformer::build_with_scoping`.
///
/// The TS transformer's enum lowering reads each member's constant value via
/// `Scoping::get_enum_member_value`. That table is only populated when the
/// builder has `enum_eval` enabled — without it, member aliases like
/// `Default = Theme.Light` fall through to the buggy reverse-mapping form for
/// string enums (`Foo[Foo["x"] = init] = "x"`), which corrupts the original
/// member's reverse mapping. Callers may chain additional options (e.g.
/// `with_check_syntax_error`, `with_stats`) on top.
pub fn semantic_builder_for_transform<'a>() -> SemanticBuilder<'a> {
  SemanticBuilder::new().with_enum_eval(true)
}

impl EcmaAst {
  /// Checks whether the body consists of source-less export clauses and, when allowed,
  /// function declarations (including named and default exports). Only statement kinds are read.
  #[inline]
  pub fn contains_only_named_exports_and_functions(&self, allow_functions: bool) -> bool {
    self
      .lock_program()
      .program()
      .body
      .iter()
      .all(|stmt| is_named_export_or_function(stmt, allow_functions))
  }

  /// Yields one flag per top-level statement, true for `export * from` and `export { … } from`.
  /// This locks once per statement, so the caller can use other accessors meanwhile.
  #[inline]
  pub fn direct_reexport_flags(&self) -> impl ExactSizeIterator<Item = bool> {
    let len = self.lock_program().program().body.len();
    (0..len).map(move |idx| {
      matches!(
        self.lock_program().program().body[idx],
        Statement::ExportAllDeclaration(_) | Statement::ExportFromDeclaration(_)
      )
    })
  }

  /// Whether the body has at least one statement and all of them are `export * from` or
  /// `export { … } from`.
  #[inline]
  pub fn contains_only_direct_reexports(&self) -> bool {
    let mut flags = self.direct_reexport_flags();
    flags.len() != 0 && flags.all(|is_reexport| is_reexport)
  }

  /// Whether the program has directives or legal comments, which must survive in the output.
  #[inline]
  pub fn has_directives_or_legal_comments(&self) -> bool {
    let guard = self.lock_program();
    let program = guard.program();
    !program.directives.is_empty() || program.comments.iter().any(Comment::is_legal)
  }

  /// Includes static imports and reexports, local export clauses, and optionally hoisted functions.
  pub fn has_only_imports_export_clauses_or_functions(&self, allow_functions: bool) -> bool {
    self.lock_program().program().body.iter().all(|stmt| {
      if stmt.as_module_declaration().is_some_and(|decl| decl.source().is_some()) {
        return true;
      }
      is_named_export_or_function(stmt, allow_functions)
    })
  }

  /// Returns the ID of a directly awaited dynamic import without options in a top-level
  /// initializer, assignment or expression statement.
  pub fn top_level_awaited_import(&self, stmt_idx: usize, offset: usize) -> Option<NodeId> {
    let guard = self.lock_program();
    let expr = match guard.program().body.get(stmt_idx)? {
      Statement::VariableDeclaration(decl) => decl.declarations.get(offset)?.init.as_ref()?,
      Statement::ExpressionStatement(stmt) => match stmt.expression.get_inner_expression() {
        Expression::AssignmentExpression(assign)
          if assign.operator.is_assign()
            && matches!(assign.left, AssignmentTarget::AssignmentTargetIdentifier(_)) =>
        {
          &assign.right
        }
        expr => expr,
      },
      _ => return None,
    };
    let Expression::AwaitExpression(awaited) = expr.get_inner_expression() else { return None };
    let argument = awaited.argument.get_inner_expression();
    let Expression::ImportExpression(import) = argument else { return None };
    import.options.is_none().then(|| argument.node_id())
  }

  pub fn make_semantic<'ast>(program: &'ast Program<'ast>) -> Semantic<'ast> {
    SemanticBuilder::new().build(program).semantic
  }

  pub fn make_scoping(&mut self) -> Scoping {
    self
      .program_cell()
      .with_dependent(|_owner, dep| Self::make_semantic(&dep.program).into_scoping())
  }

  pub fn make_symbol_table_and_scope_tree_with_semantic_builder<'a>(
    &'a mut self,
    semantic_builder: SemanticBuilder<'a>,
  ) -> Scoping {
    self.program_cell().with_dependent::<'a, Scoping>(|_owner, dep| {
      semantic_builder.build(&dep.program).semantic.into_scoping()
    })
  }
}

fn is_named_export_or_function(stmt: &Statement<'_>, allow_functions: bool) -> bool {
  match stmt {
    Statement::ExportNamedDeclaration(_) => true,
    Statement::FunctionDeclaration(_) => allow_functions,
    Statement::ExportDeclaration(export) => {
      matches!(export.declaration, Declaration::FunctionDeclaration(_)) && allow_functions
    }
    Statement::ExportDefaultDeclaration(export) => {
      allow_functions
        && matches!(export.declaration, ExportDefaultDeclarationKind::FunctionDeclaration(_))
    }
    _ => false,
  }
}
