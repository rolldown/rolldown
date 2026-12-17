use std::borrow::Cow;

use crate::owned;

#[cfg(not(any(
  all(target_arch = "aarch64", target_feature = "crc"),
  all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
const HASH_SEED1: u64 = 0x243f_6a88_85a3_08d3;
#[cfg(not(any(
  all(target_arch = "aarch64", target_feature = "crc"),
  all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
const HASH_SEED2: u64 = 0x1319_8a2e_0370_7344;
#[cfg(not(any(
  all(target_arch = "aarch64", target_feature = "crc"),
  all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
const HASH_MIX: u64 = 0xa409_3822_299f_31d0;

const U32_ID_MASK: u32 = 0x00ff_ffff;
const U32_TAG_MASK: u32 = 0xff00_0000;
pub const MAX_U32_SLOT_NAMES: usize = U32_ID_MASK as usize;

#[cfg(not(any(
  all(target_arch = "aarch64", target_feature = "crc"),
  all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
#[inline]
fn multiply_mix(x: u64, y: u64) -> u64 {
  #[cfg(any(
    all(target_pointer_width = "64", not(any(target_arch = "sparc64", target_arch = "wasm64"))),
    target_arch = "aarch64",
    target_arch = "x86_64",
    all(target_family = "wasm", target_feature = "wide-arithmetic"),
  ))]
  {
    let full = u128::from(x).wrapping_mul(u128::from(y));
    #[expect(clippy::cast_possible_truncation)]
    let lo = full as u64;
    let hi = (full >> 64) as u64;
    lo ^ hi
  }
  #[cfg(not(any(
    all(target_pointer_width = "64", not(any(target_arch = "sparc64", target_arch = "wasm64"))),
    target_arch = "aarch64",
    target_arch = "x86_64",
    all(target_family = "wasm", target_feature = "wide-arithmetic"),
  )))]
  {
    #[expect(clippy::cast_possible_truncation)]
    let lx = x as u32;
    #[expect(clippy::cast_possible_truncation)]
    let ly = y as u32;
    let hx = (x >> 32) as u32;
    let hy = (y >> 32) as u32;
    let afull = u64::from(lx).wrapping_mul(u64::from(hy));
    let bfull = u64::from(hx).wrapping_mul(u64::from(ly));
    afull ^ bfull.rotate_right(32)
  }
}

/// Hardware CRC32 string hash on `aarch64` targets with static `crc` support (e.g. Apple Silicon).
/// Mixes both halves into the high 32 bits (slot tag) and low 32 bits (bucket index).
#[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
#[inline]
fn hash_name(name: &str) -> u64 {
  use std::arch::aarch64::{__crc32cb, __crc32cd, __crc32cw};
  const SEED: u32 = 0x9e37_79b9;
  let bytes = name.as_bytes();
  let len = bytes.len();
  #[expect(clippy::cast_possible_truncation)]
  let len_u32 = len as u32;
  // SAFETY: Statically guarded by `cfg(all(target_arch = "aarch64", target_feature = "crc"))`.
  let (c1, c2) = unsafe {
    if len <= 16 {
      if len >= 8 {
        let lo = u64::from_ne_bytes(bytes[..8].try_into().expect("len >= 8"));
        let hi = u64::from_ne_bytes(bytes[len - 8..].try_into().expect("len >= 8"));
        (__crc32cd(len_u32, lo), __crc32cd(SEED, hi))
      } else if len >= 4 {
        let lo = u32::from_ne_bytes(bytes[..4].try_into().expect("len >= 4"));
        let hi = u32::from_ne_bytes(bytes[len - 4..].try_into().expect("len >= 4"));
        (__crc32cw(len_u32, lo), __crc32cw(SEED, hi))
      } else if len > 0 {
        let mut c = __crc32cb(len_u32, bytes[0]);
        c = __crc32cb(c, bytes[len >> 1]);
        c = __crc32cb(c, bytes[len - 1]);
        (c, __crc32cw(SEED, c))
      } else {
        (0, 0)
      }
    } else {
      let mut c = len_u32;
      for chunk in bytes.as_chunks::<8>().0 {
        c = __crc32cd(c, u64::from_ne_bytes(*chunk));
      }
      let tail = u64::from_ne_bytes(bytes[len - 8..].try_into().expect("len > 16"));
      let head = u64::from_ne_bytes(bytes[..8].try_into().expect("len > 16"));
      (__crc32cd(c, tail), __crc32cd(SEED, head ^ tail))
    }
  };
  (u64::from(c1 ^ c2) << 32) | u64::from(c1.rotate_left(15) ^ c2)
}

/// Hardware CRC32 string hash on `x86_64` targets with static `sse4.2` support.
#[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
#[inline]
fn hash_name(name: &str) -> u64 {
  use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u32, _mm_crc32_u64};
  const SEED_U32: u32 = 0x9e37_79b9;
  const SEED: u64 = SEED_U32 as u64;
  let bytes = name.as_bytes();
  let len = bytes.len();
  let len_u64 = len as u64;
  #[expect(clippy::cast_possible_truncation)]
  let len_u32 = len as u32;
  // SAFETY: Statically guarded by `cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))`.
  let (c1, c2) = unsafe {
    if len <= 16 {
      if len >= 8 {
        let lo = u64::from_ne_bytes(bytes[..8].try_into().expect("len >= 8"));
        let hi = u64::from_ne_bytes(bytes[len - 8..].try_into().expect("len >= 8"));
        #[expect(clippy::cast_possible_truncation)]
        let a = _mm_crc32_u64(len_u64, lo) as u32;
        #[expect(clippy::cast_possible_truncation)]
        let b = _mm_crc32_u64(SEED, hi) as u32;
        (a, b)
      } else if len >= 4 {
        let lo = u32::from_ne_bytes(bytes[..4].try_into().expect("len >= 4"));
        let hi = u32::from_ne_bytes(bytes[len - 4..].try_into().expect("len >= 4"));
        (_mm_crc32_u32(len_u32, lo), _mm_crc32_u32(SEED_U32, hi))
      } else if len > 0 {
        let mut c = _mm_crc32_u8(len_u32, bytes[0]);
        c = _mm_crc32_u8(c, bytes[len >> 1]);
        c = _mm_crc32_u8(c, bytes[len - 1]);
        (c, _mm_crc32_u32(SEED_U32, c))
      } else {
        (0, 0)
      }
    } else {
      let mut c = len_u64;
      for chunk in bytes.as_chunks::<8>().0 {
        c = _mm_crc32_u64(c, u64::from_ne_bytes(*chunk));
      }
      let tail = u64::from_ne_bytes(bytes[len - 8..].try_into().expect("len > 16"));
      let head = u64::from_ne_bytes(bytes[..8].try_into().expect("len > 16"));
      #[expect(clippy::cast_possible_truncation)]
      let a = _mm_crc32_u64(c, tail) as u32;
      #[expect(clippy::cast_possible_truncation)]
      let b = _mm_crc32_u64(SEED, head ^ tail) as u32;
      (a, b)
    }
  };
  (u64::from(c1 ^ c2) << 32) | u64::from(c1.rotate_left(15) ^ c2)
}

/// Portable single-mix string hash (wyhash-style core matching `rustc-hash`'s byte mixer without
/// the extra outer `FxHasher` multiply/rotate step). Full 64-bit output has strong avalanche across
/// both low bits (bucket index) and high bits (slot tag).
#[cfg(not(any(
  all(target_arch = "aarch64", target_feature = "crc"),
  all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
#[inline]
fn hash_name(name: &str) -> u64 {
  let bytes = name.as_bytes();
  let len = bytes.len();
  let mut s0 = HASH_SEED1;
  let mut s1 = HASH_SEED2;
  if len <= 16 {
    if len >= 8 {
      s0 ^= u64::from_ne_bytes(bytes[..8].try_into().expect("len >= 8"));
      s1 ^= u64::from_ne_bytes(bytes[len - 8..].try_into().expect("len >= 8"));
    } else if len >= 4 {
      s0 ^= u64::from(u32::from_ne_bytes(bytes[..4].try_into().expect("len >= 4")));
      s1 ^= u64::from(u32::from_ne_bytes(bytes[len - 4..].try_into().expect("len >= 4")));
    } else if len > 0 {
      s0 ^= u64::from(bytes[0]);
      s1 ^= (u64::from(bytes[len - 1]) << 8) | u64::from(bytes[len >> 1]);
    }
  } else {
    let mut bulk = &bytes[..len - 1];
    while let Some((chunk, rest)) = bulk.split_first_chunk::<16>() {
      let x = u64::from_ne_bytes(chunk[..8].try_into().expect("16-byte chunk"));
      let y = u64::from_ne_bytes(chunk[8..].try_into().expect("16-byte chunk"));
      let mixed = multiply_mix(s0 ^ x, HASH_MIX ^ y);
      s0 = s1;
      s1 = mixed;
      bulk = rest;
    }
    s0 ^= u64::from_ne_bytes(bytes[len - 16..len - 8].try_into().expect("len > 16"));
    s1 ^= u64::from_ne_bytes(bytes[len - 8..].try_into().expect("len > 16"));
  }
  multiply_mix(s0, s1) ^ (len as u64)
}

/// Compact open-addressing slot word packing a hash tag and non-zero `id + 1` (`0` = empty).
///
/// `u32` (8-bit tag + 24-bit `id + 1`) handles up to 16,777,215 names in half the cache footprint
/// (fitting typical 128–512 module chunks in L1D); `u64` (32-bit tag + 32-bit `id + 1`) serves as
/// the overflow-free fallback above that threshold.
pub trait SlotWord: Copy {
  const ZERO: Self;
  fn pack(hash: u64, id: u32) -> Self;
  fn is_empty(self) -> bool;
  fn matches_tag(self, hash: u64) -> bool;
  fn decode_id(self) -> u32;
}

impl SlotWord for u32 {
  const ZERO: Self = 0;

  #[inline]
  fn pack(hash: u64, id: u32) -> Self {
    debug_assert!(id < U32_ID_MASK);
    let tag = ((hash >> 56) as u32) << 24;
    tag | (id + 1)
  }

  #[inline]
  fn is_empty(self) -> bool {
    self == 0
  }

  #[inline]
  fn matches_tag(self, hash: u64) -> bool {
    let tag = ((hash >> 56) as u32) << 24;
    (self & U32_TAG_MASK) == tag
  }

  #[inline]
  fn decode_id(self) -> u32 {
    (self & U32_ID_MASK) - 1
  }
}

impl SlotWord for u64 {
  const ZERO: Self = 0;

  #[inline]
  fn pack(hash: u64, id: u32) -> Self {
    // `oxc_sourcemap::Token` reserves `u32::MAX` as `INVALID_ID`, so valid name ids are `< u32::MAX`.
    (hash & 0xffff_ffff_0000_0000) | u64::from(id + 1)
  }

  #[inline]
  fn is_empty(self) -> bool {
    self == 0
  }

  #[inline]
  fn matches_tag(self, hash: u64) -> bool {
    (self & 0xffff_ffff_0000_0000) == (hash & 0xffff_ffff_0000_0000)
  }

  #[inline]
  fn decode_id(self) -> u32 {
    #[expect(clippy::cast_possible_truncation)]
    let encoded = self as u32;
    encoded - 1
  }
}

#[derive(Clone, Copy)]
pub enum NameRemap {
  /// Input map has no names; drop any `name_id`.
  Empty,
  /// Input map's names map contiguously to `offset..offset + count`.
  Offset { offset: u32, count: u32 },
  /// General per-id lookup table materialized in `name_remap`.
  Table,
}

/// Encounter-order deduplicating name table whose `names` vector moves zero-copy straight into
/// the output `SourceMap`.
pub struct NameTable<S: SlotWord> {
  names: Vec<Cow<'static, str>>,
  slots: Vec<S>,
}

impl<S: SlotWord> NameTable<S> {
  pub fn with_capacity(capacity: usize) -> Self {
    if capacity == 0 {
      return Self { names: Vec::new(), slots: Vec::new() };
    }
    // Keep max load <= 33% so linear probing stays mostly single-step (minimizing branch
    // mispredictions on disjoint maps); `slots` is temporary and dropped when `into_names` returns.
    let slot_count = capacity.saturating_mul(3).max(8).next_power_of_two();
    Self { names: Vec::with_capacity(capacity), slots: vec![S::ZERO; slot_count] }
  }

  pub fn reserve_for_map(
    &mut self,
    map_names_len: usize,
    seen_named_maps: usize,
    seen_input_names: usize,
    remaining_input_names: usize,
  ) {
    let needed = self.names.len().saturating_add(map_names_len);
    if needed.saturating_mul(3) <= self.slots.len() {
      return;
    }
    let additional = if seen_named_maps >= 2 && seen_input_names >= 64 {
      let unique = self.names.len() as u128;
      let estimated = ((remaining_input_names as u128) * unique) / (seen_input_names as u128);
      usize::try_from(estimated).unwrap_or(usize::MAX).min(remaining_input_names).max(map_names_len)
    } else {
      map_names_len
    };
    self.reserve(additional);
  }

  fn reserve(&mut self, additional: usize) {
    let target = self.names.len().saturating_add(additional);
    self.names.reserve(additional);
    let new_slot_count = target.saturating_mul(3).max(8).next_power_of_two();
    if new_slot_count <= self.slots.len() {
      return;
    }
    let mut new_slots = vec![S::ZERO; new_slot_count];
    let mask = new_slot_count - 1;
    for (id, name) in self.names.iter().enumerate() {
      let hash = hash_name(name);
      #[expect(clippy::cast_possible_truncation)]
      let mut idx = (hash as usize) & mask;
      while !new_slots[idx].is_empty() {
        idx = (idx + 1) & mask;
      }
      #[expect(clippy::cast_possible_truncation)]
      let id = id as u32;
      new_slots[idx] = S::pack(hash, id);
    }
    self.slots = new_slots;
  }

  /// Interns an owned map's `names`, bulk-moving `names` in a single `extend` when all entries
  /// are new (the disjoint fast path) and avoiding remap storage whenever ids stay contiguous.
  pub fn intern_owned_names(
    &mut self,
    names: Vec<Cow<'static, str>>,
    remap_storage: &mut Vec<u32>,
  ) -> NameRemap {
    let len = names.len();
    if len == 0 {
      return NameRemap::Empty;
    }
    #[expect(clippy::cast_possible_truncation)]
    let base = self.names.len() as u32;
    #[expect(clippy::cast_possible_truncation)]
    let count = len as u32;

    let slots = self.slots.as_mut_slice();
    assert!(!slots.is_empty());
    let mask = slots.len() - 1;
    let existing_names = self.names.as_slice();
    let mut hit: Option<(usize, u32)> = None;

    for (k, name) in names.iter().enumerate() {
      let hash = hash_name(name);
      #[expect(clippy::cast_possible_truncation)]
      let mut idx = (hash as usize) & mask;
      loop {
        let slot = slots[idx];
        if slot.is_empty() {
          #[expect(clippy::cast_possible_truncation)]
          let id = base + (k as u32);
          slots[idx] = S::pack(hash, id);
          break;
        }
        if slot.matches_tag(hash) {
          let id = slot.decode_id();
          if matches_existing_name(id, base, existing_names, &names, name.as_ref()) {
            hit = Some((k, id));
            break;
          }
        }
        idx = (idx + 1) & mask;
      }
      if hit.is_some() {
        break;
      }
    }

    let Some((hit_k, hit_id)) = hit else {
      self.names.extend(names);
      return NameRemap::Offset { offset: base, count };
    };

    let mut iter = names.into_iter();
    if hit_k == 0 {
      let _ = iter.next();
      let mut is_contiguous = true;
      for (offset, name) in iter.enumerate() {
        #[expect(clippy::cast_possible_truncation)]
        let old_id = (offset + 1) as u32;
        if is_contiguous {
          if let Some(expected_id) = hit_id.checked_add(old_id)
            && self
              .names
              .get(expected_id as usize)
              .is_some_and(|existing| existing.as_ref() == name.as_ref())
          {
            continue;
          }
          let new_id = self.insert_owned_within_capacity(name);
          if u64::from(hit_id) + u64::from(old_id) != u64::from(new_id) {
            remap_storage.clear();
            remap_storage.reserve(len);
            remap_storage.extend((0..old_id).map(|i| hit_id + i));
            remap_storage.push(new_id);
            is_contiguous = false;
          }
        } else {
          let new_id = self.insert_owned_within_capacity(name);
          remap_storage.push(new_id);
        }
      }
      return if is_contiguous {
        NameRemap::Offset { offset: hit_id, count }
      } else {
        NameRemap::Table
      };
    }

    // Indices `0..hit_k` were already recorded in `self.slots` as `base..base + hit_k`; commit
    // them into `self.names`, drop the duplicate at `hit_k`, and intern the remainder.
    self.names.extend(iter.by_ref().take(hit_k));
    let _ = iter.next();
    remap_storage.clear();
    remap_storage.reserve(len);
    #[expect(clippy::cast_possible_truncation)]
    let hit_k_u32 = hit_k as u32;
    remap_storage.extend((0..hit_k_u32).map(|i| base + i));
    remap_storage.push(hit_id);
    for name in iter {
      let new_id = self.insert_owned_within_capacity(name);
      remap_storage.push(new_id);
    }
    NameRemap::Table
  }

  /// Interns a borrowed map's `names`, allocating owned strings only on deduplication misses.
  pub fn intern_borrowed_names<'a>(
    &mut self,
    mut names: impl ExactSizeIterator<Item = &'a str>,
    remap_storage: &mut Vec<u32>,
  ) -> NameRemap {
    let len = names.len();
    let Some(first_name) = names.next() else {
      return NameRemap::Empty;
    };
    let base_offset = self.insert_borrowed_within_capacity(first_name);
    #[expect(clippy::cast_possible_truncation)]
    let count = len as u32;
    let mut is_contiguous = true;
    for (idx, name) in names.enumerate() {
      let new_id = self.insert_borrowed_within_capacity(name);
      if is_contiguous {
        #[expect(clippy::cast_possible_truncation)]
        let old_id = (idx + 1) as u32;
        if u64::from(base_offset) + u64::from(old_id) != u64::from(new_id) {
          remap_storage.clear();
          remap_storage.reserve(len);
          remap_storage.extend((0..old_id).map(|i| base_offset + i));
          remap_storage.push(new_id);
          is_contiguous = false;
        }
      } else {
        remap_storage.push(new_id);
      }
    }
    if is_contiguous { NameRemap::Offset { offset: base_offset, count } } else { NameRemap::Table }
  }

  /// Inserts an owned name assuming `reserve_for_map` already ensured capacity for this map.
  #[inline]
  fn insert_owned_within_capacity(&mut self, name: Cow<'static, str>) -> u32 {
    let slots = self.slots.as_mut_slice();
    assert!(!slots.is_empty());
    let hash = hash_name(&name);
    let mask = slots.len() - 1;
    #[expect(clippy::cast_possible_truncation)]
    let mut idx = (hash as usize) & mask;
    loop {
      let slot = slots[idx];
      if slot.is_empty() {
        #[expect(clippy::cast_possible_truncation)]
        let id = self.names.len() as u32;
        self.names.push(name);
        slots[idx] = S::pack(hash, id);
        return id;
      }
      if slot.matches_tag(hash) {
        let id = slot.decode_id();
        if self.names[id as usize].as_ref() == name.as_ref() {
          return id;
        }
      }
      idx = (idx + 1) & mask;
    }
  }

  /// Inserts a borrowed name assuming `reserve_for_map` already ensured capacity for this map,
  /// allocating an owned `String` only on a miss.
  #[inline]
  fn insert_borrowed_within_capacity(&mut self, name: &str) -> u32 {
    let slots = self.slots.as_mut_slice();
    assert!(!slots.is_empty());
    let hash = hash_name(name);
    let mask = slots.len() - 1;
    #[expect(clippy::cast_possible_truncation)]
    let mut idx = (hash as usize) & mask;
    loop {
      let slot = slots[idx];
      if slot.is_empty() {
        #[expect(clippy::cast_possible_truncation)]
        let id = self.names.len() as u32;
        self.names.push(owned(name));
        slots[idx] = S::pack(hash, id);
        return id;
      }
      if slot.matches_tag(hash) {
        let id = slot.decode_id();
        if self.names[id as usize].as_ref() == name {
          return id;
        }
      }
      idx = (idx + 1) & mask;
    }
  }

  pub fn into_names(mut self) -> Vec<Cow<'static, str>> {
    // Drop excess capacity only if an adaptive estimate overshot heavily (e.g. early disjoint
    // modules followed by a long tail of duplicates).
    if self.names.capacity() > self.names.len().saturating_mul(2).max(64) {
      self.names.shrink_to_fit();
    }
    self.names
  }
}

#[inline]
fn matches_existing_name(
  id: u32,
  base: u32,
  existing_names: &[Cow<'static, str>],
  current_names: &[Cow<'static, str>],
  target: &str,
) -> bool {
  let existing = if id < base {
    existing_names[id as usize].as_ref()
  } else {
    current_names[(id - base) as usize].as_ref()
  };
  existing == target
}
