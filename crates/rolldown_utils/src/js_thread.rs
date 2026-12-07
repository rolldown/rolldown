//! Debug check that the JS thread never reaches a call that always blocks. In a browser page the
//! JS thread is the main thread, where a blocking wait traps.

use std::cell::Cell;

thread_local! {
  static IS_JS_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as a JS thread.
pub fn mark() {
  IS_JS_THREAD.set(true);
}

/// Panics in debug builds when the current thread is a JS thread. Call it before a wait that
/// always blocks, such as a thread join.
#[inline]
#[track_caller]
pub fn assert_may_block(what: &str) {
  debug_assert!(!IS_JS_THREAD.get(), "{what} must not run on the JS thread, which may not block");
}

#[cfg(test)]
mod tests {
  use super::{assert_may_block, mark};

  #[test]
  fn a_marked_thread_may_not_block() {
    assert_may_block("an unmarked thread");
    let result = std::thread::spawn(|| {
      mark();
      assert_may_block("a thread join");
    })
    .join();
    assert_eq!(result.is_err(), cfg!(debug_assertions));
  }
}
