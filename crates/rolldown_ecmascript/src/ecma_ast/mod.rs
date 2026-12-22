use std::{
  fmt::Debug,
  sync::{Mutex, MutexGuard, PoisonError},
};

use crate::EcmaCompiler;
use arcstr::ArcStr;
use oxc::{
  allocator::{Allocator, CloneIn, CloneInOptions, CloneInSemanticIds},
  ast::ast::{Program, Statement},
  span::SourceType,
};
use program_cell::{ProgramCellDependent, ProgramCellOwner};

use self::program_cell::ProgramCell;

mod r#gen;
#[cfg(debug_assertions)]
mod held_lock;
mod helpers;
pub mod program_cell;
pub use r#gen::ToSourceString;
pub use helpers::semantic_builder_for_transform;

/// An owned Oxc program, its source text, and its arena.
///
/// The incremental cache and a build can share an AST. Oxc keeps semantic IDs in `Cell`s, so a lock
/// guards the program, and shared references read it through [`Self::lock_program`]. An exclusive
/// borrow does not lock.
///
/// ```compile_fail,E0616
/// fn raw_access(ast: &rolldown_ecmascript::EcmaAst) {
///   let _ = &ast.program;
/// }
/// ```
pub struct EcmaAst {
  program: Mutex<OwnedProgram>,
  source: ArcStr,
  pub source_type: SourceType,
}

/// A program whose arena-backed fields all belong to its own arena.
struct OwnedProgram(ProgramCell);

// SAFETY: Parsing and cloning allocate into the owned arena. The unsafe builder and
// mutable accessor require callers to preserve that property. Moving the self-cell
// transfers ownership of the arena together with all of its nodes and vectors.
// See internal-docs/ast-construction/implementation.md.
unsafe impl Send for OwnedProgram {}

/// Read access to the program of a shared [`EcmaAst`].
///
/// Do not lock the same AST again or start rayon work while this is alive. Both can deadlock. In
/// debug builds, a thread that locks an AST it already holds panics instead.
///
/// ```compile_fail,E0515
/// use oxc::ast::ast::Program;
/// fn escape(ast: &rolldown_ecmascript::EcmaAst) -> &Program<'_> {
///   ast.lock_program().program()
/// }
/// ```
pub struct ProgramGuard<'a> {
  program: MutexGuard<'a, OwnedProgram>,
  #[cfg(debug_assertions)]
  _held: held_lock::HeldLock,
}

impl ProgramGuard<'_> {
  #[inline]
  pub fn program(&self) -> &Program<'_> {
    self.program.0.program()
  }
}

impl EcmaAst {
  /// All arena-backed fields of the program must belong to the allocator of the cell.
  pub(crate) fn from_cell(program: ProgramCell, source_type: SourceType) -> Self {
    let source = program.borrow_owner().source.clone();
    EcmaAst { program: Mutex::new(OwnedProgram(program)), source, source_type }
  }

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
    Self::from_cell(program, SourceType::default().with_module(true))
  }

  pub fn source(&self) -> &ArcStr {
    &self.source
  }

  /// Oxc programs have interior-mutable semantic IDs, so accessing one without the lock requires
  /// exclusivity.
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
  pub fn program_cell(&mut self) -> &ProgramCell {
    self.cell_mut()
  }

  #[inline]
  fn cell_mut(&mut self) -> &mut ProgramCell {
    &mut self.program.get_mut().unwrap_or_else(PoisonError::into_inner).0
  }

  /// Locks a program that other owners may share, such as the incremental cache.
  ///
  /// The arena is not exposed: anything a reader allocates there would stay in the cached AST.
  /// Prefer a narrow accessor in `helpers.rs` where one is enough.
  #[inline]
  pub fn lock_program(&self) -> ProgramGuard<'_> {
    // This must run before the lock call, which would hang.
    #[cfg(debug_assertions)]
    let held = held_lock::HeldLock::new(std::ptr::from_ref(&self.program).addr());
    ProgramGuard {
      // Readers do not edit the tree, so a panic in one leaves it intact.
      program: self.program.lock().unwrap_or_else(PoisonError::into_inner),
      #[cfg(debug_assertions)]
      _held: held,
    }
  }

  /// Bytes in use in the owned arena.
  #[inline]
  pub fn arena_used_bytes(&self) -> usize {
    self.lock_program().program.0.borrow_owner().allocator.used_bytes()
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
    self.cell_mut()
  }

  /// Clones each statement into the destination arena as the caller consumes it. This locks
  /// once per statement, so the caller can use other accessors meanwhile.
  pub fn clone_body_in<'a>(
    &self,
    allocator: &'a Allocator,
  ) -> impl ExactSizeIterator<Item = Statement<'a>> {
    let len = self.lock_program().program().body.len();
    (0..len).map(move |idx| self.lock_program().program().body[idx].clone_in(allocator))
  }

  /// Copies the program and its semantic IDs to an independent arena, sized for the copy.
  /// Strings from the source text are not copied, both programs borrow the same source.
  #[must_use]
  pub fn clone_with_another_arena(&self) -> EcmaAst {
    self.clone_program_into_new_arena(CloneInSemanticIds::With, 0)
  }

  /// Like [`Self::clone_with_another_arena`], with room for an edit that allocates `extra_bytes`.
  ///
  /// A copy without room is full. The first allocation of an edit then adds a chunk of twice the
  /// size of the copy.
  #[must_use]
  pub fn clone_with_extra_capacity(&self, extra_bytes: usize) -> EcmaAst {
    self.clone_program_into_new_arena(CloneInSemanticIds::With, extra_bytes)
  }

  /// Copies the program into a new arena and drops semantic IDs.
  ///
  /// The caller must rebuild semantic analysis before any `NodeId` lookup. HMR uses this because
  /// it re-runs semantic on the working tree and must leave the shared scanned AST unchanged.
  #[must_use]
  pub fn clone_without_semantic_ids(&self) -> EcmaAst {
    self.clone_program_into_new_arena(CloneInSemanticIds::Without, 0)
  }

  fn clone_program_into_new_arena(
    &self,
    semantic_ids: CloneInSemanticIds,
    extra_bytes: usize,
  ) -> EcmaAst {
    let guard = self.lock_program();
    let program = guard.program();
    let source = self.source.clone();
    let options = CloneInOptions::new(semantic_ids);
    let size = program.clone_in_size(&options.share_source_uncloned(&source));
    let program = ProgramCell::new(
      ProgramCellOwner { source, allocator: crate::ast_arena::ast_allocator(size + extra_bytes) },
      |owner| {
        let options = options.share_source_uncloned(&owner.source);
        ProgramCellDependent { program: program.clone_in_with_options(&options, &owner.allocator) }
      },
    );
    Self::from_cell(program, self.source_type)
  }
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
