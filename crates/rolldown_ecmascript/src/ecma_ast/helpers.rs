use oxc::{
  ast::ast::{
    AssignmentTarget, Declaration, ExportDefaultDeclarationKind, Expression, Program, Statement,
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
  /// function declarations (including `export function`). Only statement kinds are read.
  #[inline]
  pub fn contains_only_named_exports_and_functions(&self, allow_functions: bool) -> bool {
    self
      .program
      .program()
      .body
      .iter()
      .all(|stmt| is_named_export_or_function(stmt, allow_functions))
  }

  /// Yields one flag per top-level statement, true for `export * from` and `export { … } from`.
  #[inline]
  pub fn direct_reexport_flags(&self) -> impl ExactSizeIterator<Item = bool> {
    self.program.program().body.iter().map(|stmt| {
      matches!(stmt, Statement::ExportAllDeclaration(_) | Statement::ExportFromDeclaration(_))
    })
  }

  /// Includes static imports and reexports, local export clauses, and optionally hoisted functions.
  pub fn has_only_imports_export_clauses_or_functions(&self, allow_functions: bool) -> bool {
    self.program.program().body.iter().all(|stmt| {
      if stmt.as_module_declaration().is_some_and(|decl| decl.source().is_some()) {
        return true;
      }
      match stmt {
        Statement::ExportDefaultDeclaration(export) => {
          allow_functions
            && matches!(export.declaration, ExportDefaultDeclarationKind::FunctionDeclaration(_))
        }
        _ => is_named_export_or_function(stmt, allow_functions),
      }
    })
  }

  /// Returns the ID of a directly awaited dynamic import without options in a top-level
  /// initializer, assignment or expression statement.
  pub fn top_level_awaited_import(&self, stmt_idx: usize) -> Option<NodeId> {
    let expr = match self.program.program().body.get(stmt_idx)? {
      Statement::VariableDeclaration(decl) => {
        let [decl] = decl.declarations.as_slice() else { return None };
        decl.init.as_ref()?
      }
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
    _ => false,
  }
}
