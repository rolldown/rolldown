use oxc::{
  ast::ast::{Declaration, Program, Statement},
  semantic::{Scoping, Semantic, SemanticBuilder},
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
    self.program.program().body.iter().all(|stmt| match stmt {
      Statement::ExportNamedDeclaration(_) => true,
      Statement::FunctionDeclaration(_) => allow_functions,
      Statement::ExportDeclaration(export) => {
        matches!(export.declaration, Declaration::FunctionDeclaration(_)) && allow_functions
      }
      _ => false,
    })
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
