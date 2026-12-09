use std::{
  alloc::{GlobalAlloc, Layout, System},
  arch::wasm32::memory_size,
};

/// The free space one growth adds at least.
const GROW_AHEAD: usize = 1 << 20;

/// The most pages one `GROW_AHEAD` block grows the memory by: `malloc` adds a little to it and grows
/// in whole 64 KiB pages.
const GROW_AHEAD_PAGES: usize = GROW_AHEAD / 65536 + 1;

/// The global allocator of the threadless `wasm32-wasip1` build: Rust's `System` allocator
/// (wasi-libc's `malloc`), but the memory grows at least [`GROW_AHEAD`] at a time.
///
/// `malloc` grows the memory by the fewest 64 KiB pages that hold the request. V8 changes the page
/// permissions of the whole memory on every `memory.grow`, so one growth costs tens of microseconds
/// in a big heap, and a build that keeps placing small blocks past the end of the heap grows it
/// hundreds of times. After an allocation grew the memory, this allocator allocates and frees one
/// `GROW_AHEAD` block: `malloc` grows the memory once to fit it, and the freed block joins the free
/// space at the end of the heap, where the next small blocks go. Free space inside the heap is still
/// used first. See internal-docs/async-runtime/implementation.md, "Threadless memory".
pub struct WasmAllocator;

// SAFETY: every call goes to `System` with the same arguments.
unsafe impl GlobalAlloc for WasmAllocator {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    let pages = memory_size::<0>();
    // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
    let ptr = unsafe { System.alloc(layout) };
    grow_ahead(pages, layout.size());
    ptr
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    let pages = memory_size::<0>();
    // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
    let ptr = unsafe { System.alloc_zeroed(layout) };
    grow_ahead(pages, layout.size());
    ptr
  }

  unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    let pages = memory_size::<0>();
    // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
    let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
    grow_ahead(pages, new_size);
    new_ptr
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
    unsafe { System.dealloc(ptr, layout) };
  }
}

#[inline]
fn grow_ahead(pages_before: usize, size: usize) {
  let pages = memory_size::<0>();
  // V8 counts grown memory rounded up to a power of two, and a memory maximum is usually one, so the
  // block never takes the memory past the next power of two.
  if size >= GROW_AHEAD
    || pages == pages_before
    || pages + GROW_AHEAD_PAGES > pages.next_power_of_two()
  {
    return;
  }
  let layout = Layout::new::<[u8; GROW_AHEAD]>();
  // SAFETY: `layout` has a non-zero size, the write is inside the block, and the block is freed with
  // the layout it was allocated with.
  unsafe {
    let block = System.alloc(layout);
    if !block.is_null() {
      // LLVM removes a `malloc` whose block is only freed. The write keeps it.
      block.write_volatile(0);
      System.dealloc(block, layout);
    }
  }
}
