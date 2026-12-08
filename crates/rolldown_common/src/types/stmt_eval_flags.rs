use bitflags::bitflags;
bitflags! {
    #[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
    /// Facts used by tree shaking while evaluating a statement.
    pub struct StmtEvalFlags: u8 {
        /// CJS export write that must be preserved when the statement is included.
        const PureCjs = 1;
        /// The statement may have a side effect for tree-shaking purposes.
        const UnknownSideEffect = 1 << 1;
        /// Set with `UnknownSideEffect` when the only reads that make the statement unknown are of
        /// own data properties of top-level object literals, read before the module may have run
        /// code that changes them. Such a read runs no code: an own data property hides any getter
        /// of the prototype. Tree shaking keeps the statement, but its position against other
        /// modules does not matter.
        const ReadsOnlyFreshObjectLiterals = 1 << 2;
    }
}

impl StmtEvalFlags {
  #[inline]
  pub fn has_side_effect_for_tree_shaking(&self) -> bool {
    self.intersects(StmtEvalFlags::PureCjs | StmtEvalFlags::UnknownSideEffect)
  }
}

impl From<bool> for StmtEvalFlags {
  fn from(value: bool) -> Self {
    if value { StmtEvalFlags::UnknownSideEffect } else { StmtEvalFlags::empty() }
  }
}
