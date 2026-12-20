#[cfg(target_family = "wasm")]
mod wasm_shims {
  use std::iter::Flatten;
  pub use std::iter::Iterator as ParallelIterator;

  pub trait ParallelBridge: Sized {
    fn par_bridge(self) -> Self;
  }

  pub trait IteratorExt: Sized {
    fn flatten_iter(self) -> Flatten<Self>
    where
      Self: Iterator<Item: IntoIterator>;
  }

  impl<T: Iterator + Send> IteratorExt for T {
    fn flatten_iter(self) -> Flatten<Self>
    where
      Self: Iterator<Item: IntoIterator>,
    {
      self.flatten()
    }
  }

  impl<T: Iterator + Send> ParallelBridge for T {
    fn par_bridge(self) -> Self {
      self
    }
  }

  pub trait IntoParallelIterator: Sized {
    type Item;
    type Iter: Iterator<Item = Self::Item>;

    fn into_par_iter(self) -> Self::Iter;
  }

  impl<I> IntoParallelIterator for I
  where
    I: IntoIterator,
  {
    type Item = I::Item;
    type Iter = I::IntoIter;

    fn into_par_iter(self) -> Self::Iter {
      self.into_iter()
    }
  }

  pub trait IntoParallelRefIterator<'data> {
    type Item: 'data;
    type Iter: ParallelIterator<Item = Self::Item>;

    fn par_iter(&'data self) -> Self::Iter;
  }

  impl<'data, I: 'data + ?Sized> IntoParallelRefIterator<'data> for I
  where
    &'data I: IntoParallelIterator,
  {
    type Iter = <&'data I as IntoParallelIterator>::Iter;
    type Item = <&'data I as IntoParallelIterator>::Item;

    fn par_iter(&'data self) -> Self::Iter {
      self.into_par_iter()
    }
  }

  pub trait IntoParallelRefMutIterator<'data> {
    type Item: 'data;
    type Iter: ParallelIterator<Item = Self::Item>;

    fn par_iter_mut(&'data mut self) -> Self::Iter;
  }

  impl<'data, I: 'data + ?Sized> IntoParallelRefMutIterator<'data> for I
  where
    &'data mut I: IntoParallelIterator,
  {
    type Iter = <&'data mut I as IntoParallelIterator>::Iter;
    type Item = <&'data mut I as IntoParallelIterator>::Item;

    fn par_iter_mut(&'data mut self) -> Self::Iter {
      self.into_par_iter()
    }
  }

  pub trait ParallelSlice<T: Sync> {
    fn par_chunks(&self, chunk_size: usize) -> std::slice::Chunks<'_, T>;
  }

  impl<T: Sync> ParallelSlice<T> for [T] {
    fn par_chunks(&self, chunk_size: usize) -> std::slice::Chunks<'_, T> {
      self.chunks(chunk_size)
    }
  }

  pub fn current_num_threads() -> usize {
    1
  }

  pub fn join<A, B, RA, RB>(oper_a: A, oper_b: B) -> (RA, RB)
  where
    A: FnOnce() -> RA,
    B: FnOnce() -> RB,
  {
    (oper_a(), oper_b())
  }
}

#[cfg(target_family = "wasm")]
pub use wasm_shims::{
  IntoParallelIterator, IntoParallelRefIterator, IntoParallelRefMutIterator, IteratorExt,
  ParallelBridge, ParallelIterator, ParallelSlice, current_num_threads, join,
};

#[cfg(not(target_family = "wasm"))]
pub use rayon::iter::{
  IndexedParallelIterator, IntoParallelIterator, IntoParallelRefIterator,
  IntoParallelRefMutIterator, ParallelBridge, ParallelIterator,
};
#[cfg(not(target_family = "wasm"))]
pub use rayon::slice::{ParallelSlice, ParallelSliceMut};
#[cfg(not(target_family = "wasm"))]
pub use rayon::{current_num_threads, join};

/// Parsing and other AST passes recurse once per nesting level, so the 2 MiB default overflows
/// on deeply nested code and kills the process.
#[cfg(not(target_family = "wasm"))]
pub fn thread_stack_size() -> usize {
  // Setting a stack size overrides std's `RUST_MIN_STACK` handling, so honor it explicitly.
  std::env::var("RUST_MIN_STACK").ok().and_then(|value| value.parse().ok()).unwrap_or(8 << 20)
}

/// Builds the global pool with [`thread_stack_size`]. Does nothing if the pool is already built.
/// Builds call this instead of startup, so a process that never bundles starts no Rayon threads.
#[cfg(not(target_family = "wasm"))]
pub fn try_init_global_pool() {
  let _ = rayon::ThreadPoolBuilder::new().stack_size(thread_stack_size()).build_global();
}

fn _usages() {
  let mut demo = vec![1, 2, 3, 4, 5];
  demo.iter().par_bridge().for_each(|_| {});
  demo.iter_mut().par_bridge().for_each(|_| {});
  demo.clone().into_iter().par_bridge().for_each(|_| {});
  demo.par_iter().for_each(|_| {});
  demo.clone().into_par_iter().for_each(|_| {});
}
