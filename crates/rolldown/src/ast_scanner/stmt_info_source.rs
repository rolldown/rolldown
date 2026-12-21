use itertools::Either;
use oxc::{
  ast::{
    AstKind,
    ast::{Declaration, ExportDeclaration, Statement, VariableDeclaration, VariableDeclarator},
  },
  ast_visit::VisitJs,
};

/// The AST covered by one non-synthetic `StmtInfo`. See internal-docs/ast-mutation/implementation.md.
#[derive(Clone, Copy)]
pub enum StmtInfoSource<'s, 'ast> {
  Statement(&'s Statement<'ast>),
  Declarator {
    export: Option<&'s ExportDeclaration<'ast>>,
    declaration: &'s VariableDeclaration<'ast>,
    declarator: &'s VariableDeclarator<'ast>,
  },
}

impl<'s, 'ast> StmtInfoSource<'s, 'ast> {
  pub fn iter(stmt: &'s Statement<'ast>) -> impl ExactSizeIterator<Item = Self> {
    let (export, declaration) = match stmt {
      Statement::ExportDeclaration(export) => (Some(export.as_ref()), Some(&export.declaration)),
      _ => (None, stmt.as_declaration()),
    };
    let Some(Declaration::VariableDeclaration(declaration)) = declaration else {
      return Either::Left(std::iter::once(Self::Statement(stmt)));
    };
    Either::Right(declaration.declarations.iter().map(move |declarator| Self::Declarator {
      export,
      declaration,
      declarator,
    }))
  }

  pub fn visit(self, visitor: &mut impl VisitJs<'ast>) {
    match self {
      Self::Statement(stmt) => visitor.visit_statement(stmt),
      Self::Declarator { export, declaration, declarator } => {
        // Dynamic import usage and call purity depend on the full ancestor path.
        let export = export.map(|export| AstKind::ExportDeclaration(visitor.alloc(export)));
        if let Some(export) = export {
          visitor.enter_node(export);
        }
        let kind = AstKind::VariableDeclaration(visitor.alloc(declaration));
        visitor.enter_node(kind);
        visitor.visit_variable_declarator(declarator);
        visitor.leave_node(kind);
        if let Some(export) = export {
          visitor.leave_node(export);
        }
      }
    }
  }
}
