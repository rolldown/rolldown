use std::fmt::Debug;

use crate::EcmaCompiler;
use arcstr::ArcStr;
use oxc::{
  allocator::{Allocator, CloneIn, CloneInOptions, CloneInSemanticIds, CloneInSize},
  ast::ast::{Program, Statement},
  span::SourceType,
};
use program_cell::{ProgramCellDependent, ProgramCellOwner};

use self::program_cell::ProgramCell;

mod r#gen;
mod helpers;
pub mod program_cell;
pub use r#gen::ToSourceString;
pub use helpers::semantic_builder_for_transform;

/// An owned Oxc program, its source text, and its arena.
///
/// The raw cell is private so shared references cannot bypass the accessors.
///
/// ```compile_fail,E0616
/// fn raw_access(ast: &rolldown_ecmascript::EcmaAst) {
///   let _ = &ast.program;
/// }
/// ```
pub struct EcmaAst {
  pub(crate) program: ProgramCell,
  pub source_type: SourceType,
}

impl EcmaAst {
  /// Builds a program in its owned arena.
  ///
  /// # Safety
  /// All arena-backed fields of the returned program must belong to the supplied allocator.
  /// The program and allocator move together when the AST is sent to another thread.
  pub unsafe fn from_allocator_and_source<F>(
    source: ArcStr,
    allocator: Allocator,
    builder: F,
  ) -> Self
  where
    F: for<'a> FnOnce(&'a Allocator) -> Program<'a>,
  {
    let program = ProgramCell::new(ProgramCellOwner { source, allocator }, |owner| {
      let program = builder(&owner.allocator);
      ProgramCellDependent { program }
    });
    EcmaAst { program, source_type: SourceType::default().with_module(true) }
  }

  pub fn source(&self) -> &ArcStr {
    &self.program.borrow_owner().source
  }

  /// Oxc programs have interior-mutable semantic IDs, so accessing one requires exclusivity.
  ///
  /// ```compile_fail,E0596
  /// fn inspect_shared(ast: &rolldown_ecmascript::EcmaAst) {
  ///   let _ = ast.program();
  /// }
  /// ```
  #[inline]
  pub fn program(&mut self) -> &Program<'_> {
    self.program_cell().program()
  }

  /// Borrows the program and its allocator together for a single worker.
  #[inline]
  #[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "the Oxc arena and semantic IDs are interior mutable"
  )]
  pub fn program_cell(&mut self) -> &ProgramCell {
    &self.program
  }

  /// Borrows the program cell for an in-place edit.
  ///
  /// # Safety
  /// Every edit must keep all arena-backed fields of the program in its owned arena,
  /// including if an edit unwinds.
  ///
  /// ```compile_fail,E0133
  /// fn edit(ast: &mut rolldown_ecmascript::EcmaAst) {
  ///   let _ = ast.program_cell_mut();
  /// }
  /// ```
  #[inline]
  pub unsafe fn program_cell_mut(&mut self) -> &mut ProgramCell {
    &mut self.program
  }

  /// Clones each statement into the destination arena as the caller consumes it.
  pub fn clone_body_in<'a>(
    &self,
    allocator: &'a Allocator,
  ) -> impl ExactSizeIterator<Item = Statement<'a>> {
    self.program.program().body.iter().map(move |stmt| stmt.clone_in(allocator))
  }

  /// Copies the program and its semantic IDs to an independent arena for caching or finalization.
  /// The arena has exactly the size the copy needs. Strings from the source text are shared, not copied.
  #[must_use]
  pub fn clone_with_another_arena(&self) -> EcmaAst {
    let source = self.source().clone();
    let size = self.program.program().clone_in_size(&clone_in_options(&source));
    let mut capacity = 0;
    let program = ProgramCell::new(
      ProgramCellOwner { source, allocator: Allocator::with_exact_capacity(size) },
      |owner| {
        capacity = owner.allocator.capacity();
        let program = self
          .program
          .program()
          .clone_in_with_options(&clone_in_options(&owner.source), &owner.allocator);
        ProgramCellDependent { program }
      },
    );
    debug_assert_eq!(
      program.borrow_owner().allocator.capacity(),
      capacity,
      "the clone outgrew its size"
    );
    EcmaAst { program, source_type: self.source_type }
  }
}

fn clone_in_options(source: &str) -> CloneInOptions<'_> {
  CloneInOptions::new(CloneInSemanticIds::With).share_source(source)
}

impl Debug for EcmaAst {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Ast").field("source", &self.source()).finish_non_exhaustive()
  }
}

impl Default for EcmaAst {
  fn default() -> Self {
    EcmaCompiler::parse("", "", SourceType::default()).unwrap()
  }
}

// SAFETY: Parsing and cloning allocate into the owned arena. The unsafe builder and
// mutable accessor require callers to preserve that property. Moving the self-cell
// transfers ownership of the arena together with all of its nodes and vectors.
// See internal-docs/ast-construction/implementation.md.
unsafe impl Send for EcmaAst {}

// SAFETY: Safe shared operations only read the source, program, and allocator.
// Raw access to Oxc's interior-mutable IDs and allocator requires an exclusive borrow.
unsafe impl Sync for EcmaAst {}
