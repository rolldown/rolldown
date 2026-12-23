//! Turns a deadlock on the program lock of an `EcmaAst` into a panic in debug builds.

use std::cell::RefCell;

thread_local! {
  /// Addresses of the locks that this thread holds.
  static HELD: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Records that this thread holds a lock. The lock guard that owns this cannot move to another
/// thread, so the drop runs on the same thread.
pub struct HeldLock(usize);

impl HeldLock {
  /// # Panics
  /// If this thread already holds the lock at `address`. This also covers a rayon worker that
  /// picks up other work while it waits.
  pub fn new(address: usize) -> Self {
    let is_held = HELD.with_borrow(|held| held.contains(&address));
    assert!(!is_held, "this thread already holds the lock of this AST, so it would wait forever");
    HELD.with_borrow_mut(|held| held.push(address));
    Self(address)
  }
}

impl Drop for HeldLock {
  fn drop(&mut self) {
    HELD.with_borrow_mut(|held| held.retain(|address| *address != self.0));
  }
}

#[cfg(test)]
mod tests {
  use crate::EcmaAst;

  #[test]
  #[should_panic(expected = "already holds the lock")]
  fn locking_an_ast_twice_panics() {
    let ast = EcmaAst::default();
    let _guard = ast.lock_program();
    let _second = ast.lock_program();
  }

  #[test]
  fn other_locks_do_not_panic() {
    let (first, second) = (EcmaAst::default(), EcmaAst::default());
    let first_guard = first.lock_program();
    let _second_guard = second.lock_program();
    drop(first_guard);
    let _again = first.lock_program();
  }
}
