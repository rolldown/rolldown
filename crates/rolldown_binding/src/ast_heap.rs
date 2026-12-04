//! A separate mimalloc heap for the arenas of module ASTs.
//!
//! Module ASTs are large, and many of them stay live together from the parse
//! into code generation. Incremental builds also keep a copy of each AST
//! between builds. The arena chunks of the ASTs are put in their own mimalloc
//! heap, so that they do not share mimalloc pages with the many short-lived
//! allocations of the rest of the build. This lowers fragmentation and peak
//! RSS.
//!
//! This needs mimalloc v3: a v3 heap can allocate and free from any thread.
//! (A v2 heap belongs to the thread that created it.)
//!
//! A thread which allocates from the heap gets its own thread-local part of
//! the heap (a "theap"). `memory_reclaim` gives up the pages of these theaps
//! when rolldown is idle, as it does for the default theaps.

use std::{
  alloc::{GlobalAlloc, Layout},
  cell::Cell,
  ffi::c_void,
  sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
  },
};

use mimalloc_safe::ffi::{
  mi_free, mi_heap_collect, mi_heap_get_theap, mi_heap_malloc_aligned, mi_heap_new, mi_heap_t,
  mi_theap_quiescent_abandon,
};

/// A mimalloc heap which is never deleted.
struct AstHeap(*mut mi_heap_t);

thread_local! {
  /// Whether the calling thread has a theap of the AST heap. mimalloc creates
  /// the theap on the thread's first allocation from the heap. A free does not
  /// create one.
  static HAS_THEAP: Cell<bool> = const { Cell::new(false) };
}

// SAFETY: A mimalloc v3 heap can be used to allocate from any thread, and the
// memory can be freed from any thread ("Heaps: first-class. Can allocate from
// any thread (and be free'd from any thread)" in `mimalloc.h`). The heap is
// never deleted, so the pointer stays valid for the life of the process.
unsafe impl Send for AstHeap {}
// SAFETY: See `Send` above. `AstHeap` has no other state.
unsafe impl Sync for AstHeap {}

// SAFETY: `alloc` returns null or a block of at least `layout.size()` bytes
// aligned to `layout.align()`, from `mi_heap_malloc_aligned`. `dealloc` frees
// the block with `mi_free`, which accepts a block from any mimalloc heap.
unsafe impl GlobalAlloc for AstHeap {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    // SAFETY: `self.0` is a live heap that was returned by `mi_heap_new`.
    let ptr = unsafe { mi_heap_malloc_aligned(self.0, layout.size(), layout.align()) }.cast::<u8>();
    if !ptr.is_null() {
      HAS_THEAP.set(true);
      #[cfg(feature = "tracking_allocator")]
      rolldown_tracking_allocator::record_alloc(layout.size());
    }
    ptr
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    // SAFETY: The caller guarantees that `ptr` was returned by `alloc` above,
    // so it was allocated by mimalloc.
    unsafe { mi_free(ptr.cast::<c_void>()) };
    FREED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
    #[cfg(feature = "tracking_allocator")]
    rolldown_tracking_allocator::record_dealloc(layout.size());
  }
}

static AST_HEAP: OnceLock<AstHeap> = OnceLock::new();
static FREED_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Get the bytes freed from the AST heap since the last call.
pub fn take_freed_bytes() -> usize {
  FREED_BYTES.swap(0, Ordering::Relaxed)
}

/// Get the AST heap if the calling thread has a theap of it.
///
/// `mi_heap_get_theap` and `mi_heap_collect` create a theap on a thread that
/// has none, and most threads that `memory_reclaim` reaches never allocate
/// from the AST heap.
fn heap_of_current_thread() -> Option<*mut mi_heap_t> {
  if !HAS_THEAP.get() {
    return None;
  }
  AST_HEAP.get().map(|ast_heap| ast_heap.0)
}

/// Give up the pages of the calling thread's theap of the AST heap, so that
/// `mi_arenas_purge` can return the free ones to the OS.
///
/// Call this outside any other mimalloc call.
pub fn abandon_current_thread_pages() {
  let Some(heap) = heap_of_current_thread() else {
    return;
  };
  // SAFETY: `heap` is the AST heap, which is never deleted. The calling thread
  // has a theap of it, so `mi_heap_get_theap` returns that theap, and
  // `mi_theap_quiescent_abandon` runs on its owner thread.
  unsafe { mi_theap_quiescent_abandon(mi_heap_get_theap(heap)) };
}

/// Collect the calling thread's theap of the AST heap, as `mi_collect` does
/// for the default theap.
pub fn collect_current_thread() {
  let Some(heap) = heap_of_current_thread() else {
    return;
  };
  // SAFETY: `heap` is the AST heap, which is never deleted.
  unsafe { mi_heap_collect(heap, false) };
}

/// Create the AST heap, and register it as the chunk allocator for the arenas
/// of module ASTs.
///
/// If mimalloc cannot create the heap, the arenas use the global allocator.
pub fn init() {
  if AST_HEAP.get().is_some() {
    return;
  }
  // SAFETY: `mi_heap_new` has no preconditions.
  let heap = unsafe { mi_heap_new() };
  if heap.is_null() {
    return;
  }
  let ast_heap = AST_HEAP.get_or_init(|| AstHeap(heap));
  rolldown_ecmascript::set_ast_chunk_allocator(ast_heap);
}
