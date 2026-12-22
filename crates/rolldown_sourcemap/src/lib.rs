mod name_table;
mod resolve_sources;
mod source;
mod source_joiner;

use std::borrow::Cow;

use oxc_sourcemap::{LookupCursor, SourceMapParts, Token};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

pub use oxc_sourcemap::{JSONSourceMap, OwnedSourceMap, SourceMapBuilder, SourcemapVisualizer};
pub use resolve_sources::{resolve_sources_against_module, source_names_module};
pub use source_joiner::SourceJoiner;

/// Rolldown always stores and produces owned sourcemaps, so we alias the
/// lifetime-parameterized `oxc_sourcemap::SourceMap` to its `'static` form.
pub type SourceMap = oxc_sourcemap::SourceMap<'static>;

/// The lifetime-parameterized sourcemap, for callers that collapse a map
/// which still borrows its source (for example an oxc codegen map) and must
/// not `into_owned` it first.
pub type SourceMapRef<'a> = oxc_sourcemap::SourceMap<'a>;

/// Parses a sourcemap from its JSON form. `None` if the JSON is not a valid sourcemap.
pub fn sourcemap_from_json(json: &str) -> Option<SourceMap> {
  oxc_sourcemap::SourceMap::from_json_string(json).ok().map(oxc_sourcemap::SourceMap::into_owned)
}

pub use crate::source::{SharedSourceMapSource, Source, SourceMapSource};

/// Strips the first `lines` destination lines from the sourcemap, decrementing all remaining
/// destination line numbers accordingly. Used to re-anchor a sourcemap after removing a
/// prefix (e.g. a shebang line) from the generated code.
///
/// Reuses the map's existing allocations: strings are moved, and the token buffer is mutated
/// in place unless tokens have to be dropped (only when some token maps into the stripped
/// prefix, which rolldown's own maps never do — prepended text carries no tokens).
pub fn adjust_sourcemap_dst_lines(sourcemap: SourceMap, lines: u32) -> SourceMap {
  if lines == 0 {
    return sourcemap;
  }

  let shift = |token: &Token| {
    Token::new(
      token.get_dst_line() - lines,
      token.get_dst_col(),
      token.get_src_line(),
      token.get_src_col(),
      token.get_source_id(),
      token.get_name_id(),
    )
  };

  let mut parts = sourcemap.into_parts();
  if parts.tokens.iter().any(|t| t.get_dst_line() < lines) {
    parts.tokens = parts.tokens.iter().filter(|t| t.get_dst_line() >= lines).map(shift).collect();
  } else {
    for token in &mut parts.tokens {
      *token = shift(token);
    }
  }
  // The chunk boundaries and VLQ baselines in `token_chunks` describe the pre-shift tokens.
  parts.token_chunks = None;

  SourceMap::from_parts(parts)
}

/// Builds an empty sourcemap with no tokens, sources, names, or contents.
pub fn empty_sourcemap() -> SourceMap {
  SourceMap::new(None, vec![], None, vec![], vec![], Box::new([]), None)
}

// <https://github.com/rollup/rollup/blob/master/src/utils/collapseSourcemaps.ts>
//
// Input maps may borrow their strings (e.g. a codegen map borrowing the source it was
// printed from) — the output is always owned, since it copies every string it keeps.
// This lets callers collapse a freshly generated map without `into_owned`-ing it first.
pub fn collapse_sourcemaps(sourcemap_chain: &[&oxc_sourcemap::SourceMap<'_>]) -> SourceMap {
  debug_assert!(sourcemap_chain.len() > 1);
  if sourcemap_chain.len() == 1 {
    // If there's only one sourcemap, return it as is.
    return sourcemap_chain[0].clone().into_owned();
  }
  let (tokens, names) = remap_chain(sourcemap_chain);
  let (sources, source_contents) = copy_sources(sourcemap_chain[0], None);
  SourceMap::new(None, names, None, sources, source_contents, tokens, None)
}

/// Collapses `[origin_map, second_map]` while consuming both maps by value so `origin_map`'s
/// `sources` and `source_contents` and surviving `names` from either map are moved directly
/// without cloning, while pruning unreferenced/overridden names and deduplicating surviving names.
pub fn collapse_two_sourcemaps_owned(origin_map: SourceMap, second_map: SourceMap) -> SourceMap {
  let origin_name_count = origin_map.get_names().len();
  let second_name_count = second_map.get_names().len();
  let total_names = origin_name_count + second_name_count;
  #[expect(clippy::cast_possible_truncation)]
  let origin_name_count_u32 = origin_name_count as u32;
  #[expect(clippy::cast_possible_truncation)]
  let second_name_count_u32 = second_name_count as u32;

  let (tokens, kept_raw_ids) = {
    let maps = [&origin_map, &second_map];
    let mut name_interner = NameInterner::new(&maps, total_names);
    let mut chain = [(origin_map.lookup_cursor(), 0u32, origin_name_count_u32)];
    let tokens = match (origin_name_count == 0, total_names == 0) {
      (_, true) => remap_tokens::<false, false>(&second_map, &mut chain, 0, 0, &mut name_interner),
      (true, false) => remap_tokens::<false, true>(
        &second_map,
        &mut chain,
        0,
        second_name_count_u32,
        &mut name_interner,
      ),
      (false, false) => remap_tokens::<true, true>(
        &second_map,
        &mut chain,
        origin_name_count_u32,
        second_name_count_u32,
        &mut name_interner,
      ),
    };
    (tokens, name_interner.into_kept_raw_ids())
  };

  let mut origin_parts = origin_map.into_parts();
  let names = if kept_raw_ids.is_empty() {
    Vec::new()
  } else {
    let mut second_parts = second_map.into_parts();
    let mut names = Vec::with_capacity(kept_raw_ids.len());
    for raw_id in kept_raw_ids {
      let raw_idx = raw_id as usize;
      // Each `raw_id` in `kept_raw_ids` is strictly distinct, so moving each slot out once is safe.
      let name = if raw_idx < origin_name_count {
        std::mem::take(&mut origin_parts.names[raw_idx])
      } else {
        std::mem::take(&mut second_parts.names[raw_idx - origin_name_count])
      };
      names.push(name);
    }
    names
  };

  SourceMap::new(
    None,
    names,
    None,
    origin_parts.sources,
    origin_parts.source_contents,
    tokens,
    None,
  )
}

/// Like `collapse_sourcemaps`, but keeps only the sources and names that a traced token
/// references, as Rollup's `traceMappings()` does. So a map with no mappings (e.g. a transform's
/// `{ mappings: '' }`) cuts out the code before it. A chain of one map is traced too, but it
/// keeps its other fields, such as `sourceRoot`, as `getCombinedSourcemap` did before.
///
/// The result copies only the strings that it keeps and deduplicates surviving names.
pub fn collapse_sourcemaps_traced(sourcemap_chain: &[&oxc_sourcemap::SourceMap<'_>]) -> SourceMap {
  if let [map] = sourcemap_chain {
    return trace_single_map(map);
  }
  let first_map = sourcemap_chain.first().expect("sourcemap_chain should not be empty");
  let (mut tokens, names) = remap_chain(sourcemap_chain);
  let (mut stack_flags, mut heap_flags) = ([false; 64], Vec::new());
  let source_used = source_flags(first_map.get_sources().len(), &mut stack_flags, &mut heap_flags);
  let scan = scan_sources(tokens.iter().copied(), source_used);
  let source_used = (!scan.every_source_used).then_some(&*source_used);
  if let Some(used) = source_used
    && ids_change(used, scan.source_out_of_range)
  {
    let source_ids = renumber_used(used);
    for token in &mut tokens {
      if let Some(id) = token.get_source_id() {
        *token = Token::new(
          token.get_dst_line(),
          token.get_dst_col(),
          token.get_src_line(),
          token.get_src_col(),
          new_id(&source_ids, id),
          token.get_name_id(),
        );
      }
    }
  }
  let (sources, source_contents) = copy_sources(first_map, source_used);
  SourceMap::new(None, names, None, sources, source_contents, tokens, None)
}

/// One map has nothing to remap. When a token references every source and name and no duplicate
/// names exist, the map is copied as is. Otherwise, the copy keeps the other fields, but not
/// `token_chunks`.
fn trace_single_map(map: &oxc_sourcemap::SourceMap<'_>) -> SourceMap {
  let (mut stack_flags, mut heap_flags) = ([false; 64], Vec::new());
  let source_used = source_flags(map.get_sources().len(), &mut stack_flags, &mut heap_flags);
  let scan = scan_sources(map.get_tokens(), source_used);
  let name_count = map.get_names().len();
  let (name_used, name_out_of_range) = if name_count == 0 {
    // Each name id is out of range, so the name scan is not necessary. The result is used only
    // when a source goes, and then the source scan read every token.
    (Vec::new(), scan.has_name_id)
  } else {
    mark_names(map)
  };
  let used_name_count = name_used.iter().filter(|&&used| used).count();
  let every_name_used = used_name_count == name_count;
  if scan.every_source_used && every_name_used && (name_count == 0 || !name_out_of_range) {
    let has_duplicate_names = name_count > 1 && {
      let mut seen = FxHashSet::with_capacity_and_hasher(name_count, FxBuildHasher);
      !map.get_names().all(|name| seen.insert(name))
    };
    if !has_duplicate_names {
      return map.clone().into_owned();
    }
  }

  let source_used = (!scan.every_source_used).then_some(&*source_used);
  let source_ids = source_used.map(renumber_used);
  let source_ids_change =
    source_used.is_some_and(|used| ids_change(used, scan.source_out_of_range));

  let (names, name_remap) =
    compact_single_map_names(map, &name_used, used_name_count, name_out_of_range);

  let (sources, source_contents) = copy_sources(map, source_used);
  let ignore_list = map.get_ignore_list().map(|ids| match source_ids.as_deref() {
    Some(source_ids) => ids.iter().filter_map(|&id| new_id(source_ids, id)).collect(),
    None => ids.to_vec(),
  });
  let new_ids =
    NewIds { sources: source_ids_change.then_some(source_ids).flatten(), names: name_remap };
  SourceMap::from_parts(SourceMapParts {
    file: map.get_file().map(owned),
    names,
    source_root: map.get_source_root().map(owned),
    sources,
    source_contents,
    tokens: if new_ids.keeps_ids() {
      map.get_tokens().collect()
    } else {
      map.get_tokens().map(|token| new_ids.apply(token)).collect()
    },
    // The VLQ baselines in `token_chunks` describe the old ids.
    token_chunks: None,
    ignore_list,
    debug_id: map.get_debug_id().map(owned),
    scopes: None,
    ranges: None,
  })
}

/// Compacts and deduplicates the referenced names of a single map in original first-occurrence
/// order, sizing the output vector for the live names and avoiding a remap allocation when live
/// ids are unchanged (e.g. only trailing unused names are dropped).
fn compact_single_map_names(
  map: &oxc_sourcemap::SourceMap<'_>,
  name_used: &[bool],
  used_name_count: usize,
  name_out_of_range: bool,
) -> (Vec<Cow<'static, str>>, Option<Vec<Option<u32>>>) {
  if used_name_count == 0 {
    return (Vec::new(), name_out_of_range.then(Vec::new));
  }
  if used_name_count == 1 {
    let only_id = name_used.iter().position(|&used| used).expect("used_name_count == 1");
    #[expect(clippy::cast_possible_truncation)]
    let name = map.get_name(only_id as u32).expect("used name id is in range");
    let names = vec![owned(name)];
    let name_remap = (only_id != 0 || name_out_of_range).then(|| {
      let mut remap = vec![None; only_id + 1];
      remap[only_id] = Some(0);
      remap
    });
    return (names, name_remap);
  }

  let last_used = name_used.iter().rposition(|&used| used).expect("used_name_count > 1");
  let mut names = Vec::with_capacity(used_name_count);
  let mut seen = FxHashMap::with_capacity_and_hasher(used_name_count, FxBuildHasher);
  let mut name_remap: Option<Vec<Option<u32>>> = None;

  for (old_id, (name, &used)) in map.get_names().zip(&name_used[..=last_used]).enumerate() {
    if !used {
      if let Some(remap) = &mut name_remap {
        remap.push(None);
      }
      continue;
    }
    let new_id = *seen.entry(name).or_insert_with(|| {
      #[expect(clippy::cast_possible_truncation)]
      let id = names.len() as u32;
      names.push(owned(name));
      id
    });
    if new_id as usize != old_id {
      let remap = name_remap.get_or_insert_with(|| {
        let mut remap = Vec::with_capacity(last_used + 1);
        #[expect(clippy::cast_possible_truncation)]
        remap.extend((0..old_id).map(|i| name_used[i].then_some(i as u32)));
        remap
      });
      remap.push(Some(new_id));
    } else if let Some(remap) = &mut name_remap {
      remap.push(Some(new_id));
    }
  }

  if names.len() < names.capacity() {
    names.shrink_to_fit();
  }
  if name_out_of_range && name_remap.is_none() {
    #[expect(clippy::cast_possible_truncation)]
    let remap = (0..=last_used).map(|i| name_used[i].then_some(i as u32)).collect();
    name_remap = Some(remap);
  }
  (names, name_remap)
}

/// Returns one flag for each of `count` sources. Most maps have few sources, so the flags usually
/// fit in `stack`.
fn source_flags<'a>(
  count: usize,
  stack: &'a mut [bool; 64],
  heap: &'a mut Vec<bool>,
) -> &'a mut [bool] {
  if count <= stack.len() {
    &mut stack[..count]
  } else {
    heap.resize(count, false);
    heap
  }
}

/// What `scan_sources` found in the tokens that it read.
struct SourceScan {
  /// A token references each source.
  every_source_used: bool,
  /// A token has a source id out of range.
  source_out_of_range: bool,
  /// A token has a name id.
  has_name_id: bool,
}

/// Marks the sources that the tokens reference. The scan stops when every source is marked, so it
/// reads every token only when a source goes. A module map usually has one source, so the scan
/// usually stops at its first mapped token.
fn scan_sources(tokens: impl Iterator<Item = Token>, used: &mut [bool]) -> SourceScan {
  let mut unmarked = used.len();
  let mut source_out_of_range = false;
  let mut has_name_id = false;
  for token in tokens {
    if unmarked == 0 {
      break;
    }
    has_name_id |= token.get_name_id().is_some();
    if let Some(id) = token.get_source_id() {
      match used.get_mut(id as usize) {
        Some(flag) => unmarked -= usize::from(!std::mem::replace(flag, true)),
        None => source_out_of_range = true,
      }
    }
  }
  SourceScan { every_source_used: unmarked == 0, source_out_of_range, has_name_id }
}

/// Returns which names the tokens of `map` reference, and `true` when a token has a name id out of
/// range.
fn mark_names(map: &oxc_sourcemap::SourceMap<'_>) -> (Vec<bool>, bool) {
  let name_count = map.get_names().len();
  // Flag `name_count` is for the ids out of range, and the flag after it is for the tokens
  // without a name, so the loop needs no branch.
  let mut used = vec![false; name_count + 2];
  for token in map.get_tokens() {
    used[token.get_name_id().map_or(name_count + 1, |id| (id as usize).min(name_count))] = true;
  }
  let out_of_range = used[name_count];
  used.truncate(name_count);
  (used, out_of_range)
}

/// Returns `true` when the new ids change a token's id. The kept items keep their ids when they
/// come before the items that go, and no token has an id out of range.
fn ids_change(used: &[bool], out_of_range: bool) -> bool {
  out_of_range || used.iter().skip_while(|&&used| used).any(|&used| used)
}

/// The new ids of the tokens. A table is `None` when the tokens keep those ids.
struct NewIds {
  sources: Option<Vec<Option<u32>>>,
  names: Option<Vec<Option<u32>>>,
}

impl NewIds {
  fn keeps_ids(&self) -> bool {
    self.sources.is_none() && self.names.is_none()
  }

  /// A token loses an id that points to a dropped item or out of range.
  fn apply(&self, token: Token) -> Token {
    let renumber = |ids: Option<&[Option<u32>]>, id: Option<u32>| {
      ids.map_or(id, |ids| id.and_then(|id| new_id(ids, id)))
    };
    Token::new(
      token.get_dst_line(),
      token.get_dst_col(),
      token.get_src_line(),
      token.get_src_col(),
      renumber(self.sources.as_deref(), token.get_source_id()),
      renumber(self.names.as_deref(), token.get_name_id()),
    )
  }
}

fn new_id(ids: &[Option<u32>], id: u32) -> Option<u32> {
  ids.get(id as usize).copied().flatten()
}

/// Maps each old id to its new id, or to `None` when the item is dropped.
fn renumber_used(used: &[bool]) -> Vec<Option<u32>> {
  let mut next_id = 0;
  used
    .iter()
    .map(|&used| {
      used.then(|| {
        let id = next_id;
        next_id += 1;
        id
      })
    })
    .collect()
}

pub(crate) fn owned(value: &str) -> Cow<'static, str> {
  Cow::Owned(value.to_owned())
}

/// Returns the item when its flag is set.
fn kept<T>((item, &used): (T, &bool)) -> Option<T> {
  used.then_some(item)
}

type SourcesAndContents = (Vec<Option<Cow<'static, str>>>, Vec<Option<Cow<'static, str>>>);

/// Copies the sources of `map` and their contents. With `used`, it copies only the marked sources,
/// and it drops the contents past the last source.
fn copy_sources(map: &oxc_sourcemap::SourceMap<'_>, used: Option<&[bool]>) -> SourcesAndContents {
  let Some(used) = used else {
    return (
      map.get_sources().map(|source| source.map(owned)).collect(),
      map.get_source_contents().map(|content| content.map(owned)).collect(),
    );
  };
  (
    map.get_sources().zip(used).filter_map(kept).map(|source| source.map(owned)).collect(),
    map
      .get_source_contents()
      .zip(used)
      .filter_map(kept)
      .map(|content| content.map(owned))
      .collect(),
  )
}

const UNINTERNED_NAME_ID: u32 = u32::MAX;

/// Lazily prunes unreferenced/overridden names and deduplicates surviving names in a single pass
/// during token remapping.
///
/// The hot path (`intern`) is a single bounds-checked `u32` load with no hashing; `intern_slow`
/// runs at most once per actually-referenced raw name id (dead or overridden names are never
/// hashed or copied), recording `kept_raw_ids` in deterministic first-reference order.
struct NameInterner<'a, 'm, 'd> {
  maps: &'a [&'m oxc_sourcemap::SourceMap<'d>],
  raw_to_new: Vec<u32>,
  str_to_new: FxHashMap<&'m str, u32>,
  kept_raw_ids: Vec<u32>,
}

impl<'a, 'm, 'd> NameInterner<'a, 'm, 'd> {
  fn empty() -> Self {
    Self {
      maps: &[],
      raw_to_new: Vec::new(),
      str_to_new: FxHashMap::default(),
      kept_raw_ids: Vec::new(),
    }
  }

  fn new(maps: &'a [&'m oxc_sourcemap::SourceMap<'d>], total_names: usize) -> Self {
    if total_names == 0 {
      return Self::empty();
    }
    Self {
      maps,
      raw_to_new: vec![UNINTERNED_NAME_ID; total_names],
      str_to_new: FxHashMap::default(),
      kept_raw_ids: Vec::new(),
    }
  }

  #[expect(clippy::inline_always, reason = "hot per-token name lookup during remap")]
  #[inline(always)]
  fn intern(&mut self, raw_id: u32) -> Option<u32> {
    let cached = *self.raw_to_new.get(raw_id as usize)?;
    if cached != UNINTERNED_NAME_ID {
      return Some(cached);
    }
    self.intern_slow(raw_id)
  }

  #[cold]
  #[inline(never)]
  fn intern_slow(&mut self, raw_id: u32) -> Option<u32> {
    let name = self.resolve_raw_name(raw_id)?;
    let new_id = *self.str_to_new.entry(name).or_insert_with(|| {
      #[expect(clippy::cast_possible_truncation)]
      let id = self.kept_raw_ids.len() as u32;
      self.kept_raw_ids.push(raw_id);
      id
    });
    self.raw_to_new[raw_id as usize] = new_id;
    Some(new_id)
  }

  fn resolve_raw_name(&self, raw_id: u32) -> Option<&'m str> {
    let mut remaining = raw_id as usize;
    for map in self.maps {
      let len = map.get_names().len();
      if remaining < len {
        #[expect(clippy::cast_possible_truncation)]
        return map.get_name(remaining as u32);
      }
      remaining -= len;
    }
    None
  }

  fn into_kept_raw_ids(self) -> Vec<u32> {
    self.kept_raw_ids
  }

  fn collect_owned_names(&self) -> Vec<Cow<'static, str>> {
    if self.kept_raw_ids.is_empty() {
      return Vec::new();
    }
    let mut names = Vec::with_capacity(self.kept_raw_ids.len());
    for &raw_id in &self.kept_raw_ids {
      let name = self
        .resolve_raw_name(raw_id)
        .expect("kept_raw_ids only contains validated in-range raw name ids");
      names.push(owned(name));
    }
    names
  }
}

/// Remaps the last map's tokens through the earlier maps while lazily pruning unreferenced /
/// overridden names and deduplicating surviving names in deterministic first-reference order.
fn remap_chain(
  sourcemap_chain: &[&oxc_sourcemap::SourceMap<'_>],
) -> (Box<[Token]>, Vec<Cow<'static, str>>) {
  let (last_map, chain_without_last) =
    sourcemap_chain.split_last().expect("sourcemap_chain should not be empty");

  // A token's raw name id is `local_id + offset`, where `offset` counts the names of the maps
  // before its map. Storing each map's `name_count` guards against malformed out-of-range ids
  // aliasing into a later map's range.
  let mut offset = 0u32;
  // Pre-compute lookup tables paired with their offsets in reverse order so we avoid reversing
  // on every token lookup.
  let mut chain_with_offsets: Vec<_> = chain_without_last
    .iter()
    .map(|sourcemap| {
      let map_offset = offset;
      #[expect(clippy::cast_possible_truncation)]
      let name_count = sourcemap.get_names().len() as u32;
      offset += name_count;
      (sourcemap.lookup_cursor(), map_offset, name_count)
    })
    .collect();
  chain_with_offsets.reverse();
  let last_offset = offset;
  #[expect(clippy::cast_possible_truncation)]
  let last_name_count = last_map.get_names().len() as u32;
  let total_names = (last_offset as usize) + (last_name_count as usize);
  if total_names == 0 {
    let mut name_interner = NameInterner::empty();
    let tokens =
      remap_tokens::<false, false>(last_map, &mut chain_with_offsets, 0, 0, &mut name_interner);
    return (tokens, Vec::new());
  }

  let mut name_interner = NameInterner::new(sourcemap_chain, total_names);
  // `last_offset` counts the names of every map before the last one. When it is 0, only
  // `last_map` has names, so the remap loop skips per-hop name tracking.
  let tokens = if last_offset == 0 {
    remap_tokens::<false, true>(
      last_map,
      &mut chain_with_offsets,
      0,
      last_name_count,
      &mut name_interner,
    )
  } else {
    remap_tokens::<true, true>(
      last_map,
      &mut chain_with_offsets,
      last_offset,
      last_name_count,
      &mut name_interner,
    )
  };
  let names = name_interner.collect_owned_names();
  (tokens, names)
}

/// Remaps `last_map`'s tokens through `chain`, the earlier maps with the nearest one first.
/// `TRACK_NAMES` and `INTERN_NAMES` are consts so that a nameless chain compiles without name
/// tracking or interning, and a chain with names only in `last_map` skips per-hop name lookup.
fn remap_tokens<const TRACK_NAMES: bool, const INTERN_NAMES: bool>(
  last_map: &oxc_sourcemap::SourceMap<'_>,
  chain: &mut [(LookupCursor<'_>, u32, u32)],
  last_offset: u32,
  last_name_count: u32,
  name_interner: &mut NameInterner<'_, '_, '_>,
) -> Box<[Token]> {
  // Remapping only needs numeric token fields, not the source/name strings that
  // SourceViewToken associates with a map. Keep raw tokens throughout the chain.
  let mut tokens = last_map.get_tokens();
  let mut remapped = Vec::with_capacity(tokens.size_hint().0);

  // Fast path: while every token traces to a mapped token, each one emits exactly one mapped
  // token, in order, so no unmapped segment exists and none of the per-line bookkeeping of the
  // general loop below is needed. The first token that does not trace hands the rest of the map
  // to that loop, which resumes its per-line state from the tokens emitted so far.
  let mut untraced = None;
  for token in tokens.by_ref() {
    let Some(mapped) = trace_token::<TRACK_NAMES, INTERN_NAMES>(
      token,
      chain,
      last_offset,
      last_name_count,
      name_interner,
    ) else {
      untraced = Some(token);
      break;
    };
    remapped.push(mapped);
  }

  if let Some(token) = untraced {
    remap_tokens_with_unmapped::<TRACK_NAMES, INTERN_NAMES>(
      token,
      tokens,
      &mut remapped,
      chain,
      last_offset,
      last_name_count,
      name_interner,
    );
  }
  remapped.into_boxed_slice()
}

/// The general remap loop, for a map with an unmapped segment. `first` is the token the fast path
/// stopped at (already known not to trace), and `remapped` holds the tokens it emitted: one mapped
/// token per token. Handling `first` up front — terminating the mapped range if it is on the same
/// line as the last emitted token, or deferring it as a leading unmapped segment otherwise — avoids
/// re-tracing `first` and lets the loop iterate the remaining `tokens` directly.
///
/// Kept out of line so its state machine cannot slow the fast path down.
#[inline(never)]
fn remap_tokens_with_unmapped<const TRACK_NAMES: bool, const INTERN_NAMES: bool>(
  first: Token,
  tokens: impl Iterator<Item = Token>,
  remapped: &mut Vec<Token>,
  chain: &mut [(LookupCursor<'_>, u32, u32)],
  last_offset: u32,
  last_name_count: u32,
  name_interner: &mut NameInterner<'_, '_, '_>,
) {
  let mut dst_line = first.get_dst_line();
  let first_unmapped = Token::new(dst_line, first.get_dst_col(), 0, 0, None, None);
  let same_line = remapped.last().is_some_and(|token| token.get_dst_line() == dst_line);
  let mut has_mapping = same_line;
  let mut is_mapped = false;
  let mut leading_unmapped = if same_line {
    remapped.push(first_unmapped);
    None
  } else {
    Some(first_unmapped)
  };

  for token in tokens {
    if dst_line != token.get_dst_line() {
      dst_line = token.get_dst_line();
      has_mapping = false;
      is_mapped = false;
      leading_unmapped = None;
    }

    let unmapped_token = || Token::new(token.get_dst_line(), token.get_dst_col(), 0, 0, None, None);
    let mapped_token = trace_token::<TRACK_NAMES, INTERN_NAMES>(
      token,
      chain,
      last_offset,
      last_name_count,
      name_interner,
    );

    if let Some(mapped_token) = mapped_token {
      if !has_mapping {
        // Keep a leading unmapped segment when this line later becomes mapped. Approximate
        // lookups clamp positions before the first segment, so dropping it would extend the
        // first mapping backwards during another composition.
        if let Some(leading_unmapped) = leading_unmapped.take() {
          remapped.push(leading_unmapped);
        }
        has_mapping = true;
      }
      remapped.push(mapped_token);
      is_mapped = true;
    } else if is_mapped {
      // One segment is enough to terminate the mapped range. Further misses on this line remain
      // unmapped without additional tokens.
      remapped.push(unmapped_token());
      is_mapped = false;
    } else if !has_mapping && leading_unmapped.is_none() {
      // Defer this segment until the line produces a mapping. A wholly unmapped line needs no
      // tokens, but a leading unmapped range before a later mapping must remain explicit.
      leading_unmapped = Some(unmapped_token());
    }
  }
}

/// Traces `token` through `chain` and returns the token it emits: its generated position with the
/// traced source position, source, and interned name. `None` when the token is unmapped or a hop
/// finds no token or an unmapped one. An earlier map's valid name wins over a downstream one.
///
/// Both remap loops call this for every token; `inline(always)` keeps the call out of the fast
/// path, where tracing is the whole per-token work.
#[expect(clippy::inline_always, reason = "the remap loops trace every token through it")]
#[inline(always)]
fn trace_token<const TRACK_NAMES: bool, const INTERN_NAMES: bool>(
  token: Token,
  chain: &mut [(LookupCursor<'_>, u32, u32)],
  last_offset: u32,
  last_name_count: u32,
  name_interner: &mut NameInterner<'_, '_, '_>,
) -> Option<Token> {
  token.get_source_id()?;

  let mut original_token = token;
  let mut name_id = if INTERN_NAMES {
    if TRACK_NAMES {
      token.get_name_id().filter(|&id| id < last_name_count).map(|id| id + last_offset)
    } else {
      // `TRACK_NAMES` is false only when `last_offset == 0`; `name_interner.intern` checks range.
      token.get_name_id()
    }
  } else {
    None
  };
  for (lookup, offset, name_count) in chain.iter_mut() {
    let traced =
      lookup.lookup_token_approx(original_token.get_src_line(), original_token.get_src_col())?;
    traced.get_source_id()?;
    if TRACK_NAMES {
      // Prefer the name from this (earlier) map; otherwise carry forward the downstream one.
      // Guard per-map bounds so a malformed out-of-range id cannot alias into a later map.
      name_id =
        traced.get_name_id().filter(|&id| id < *name_count).map(|id| id + *offset).or(name_id);
    }
    original_token = traced;
  }

  let name_id = if INTERN_NAMES { name_id.and_then(|id| name_interner.intern(id)) } else { None };
  Some(Token::new(
    token.get_dst_line(),
    token.get_dst_col(),
    original_token.get_src_line(),
    original_token.get_src_col(),
    original_token.get_source_id(),
    name_id,
  ))
}

#[test]
fn test_lookup_cursor_matches_approximate_lookup() {
  let mut tokens =
    vec![Token::new(0, 5, 1, 0, Some(0), None), Token::new(0, 5, 2, 0, Some(0), Some(0))];
  tokens.extend(
    (9..120)
      .step_by(3)
      .map(|column| Token::new(0, column, 0, column, (column % 2 == 0).then_some(0), None)),
  );
  tokens.extend([Token::new(2, 0, 3, 0, Some(0), None), Token::new(2, 4, 3, 4, Some(0), Some(0))]);
  let map = SourceMap::new(
    None,
    vec!["name".into()],
    None,
    vec![Some("source.js".into())],
    vec![None],
    tokens.into_boxed_slice(),
    None,
  );
  let table = map.generate_lookup_table();
  let mut lookup = map.lookup_cursor();
  let mut check = |line, column| {
    assert_eq!(
      lookup.lookup_token_approx(line, column),
      map.lookup_token_approx(&table, line, column),
      "query ({line}, {column})"
    );
  };
  // Sequential scans, repeated queries, and backwards movement across duplicate columns.
  for column in (0..140).chain((0..140).rev()) {
    check(0, column);
    check(0, column);
  }
  // Empty/missing lines, distant jumps, and a return to a previously cached line.
  for (line, column) in [(2, 4), (1, 0), (0, 5), (0, u32::MAX), (0, 5), (u32::MAX, 0)] {
    check(line, column);
  }
  let mut state = 1_u32;
  for _ in 0..512 {
    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    check(state % 4, (state >> 8) % 140);
  }
  let empty = empty_sourcemap();
  assert_eq!(empty.lookup_cursor().lookup_token_approx(0, 0), None);
}

#[test]
fn test_collapse_sourcemaps() {
  use crate::{SourceJoiner, SourceMapSource, collapse_sourcemaps};
  use oxc::{
    allocator::Allocator,
    codegen::{Codegen, CodegenOptions, CodegenReturn, CommentOptions},
    parser::Parser,
    span::SourceType,
  };
  use oxc_sourcemap::SourcemapVisualizer;

  let allocator = Allocator::default();

  let mut source_joiner = SourceJoiner::default();

  let filename = "foo.js".to_string();
  let source_text = "const foo = 1; console.log(foo);\n".to_string();
  let source_type = SourceType::from_path(&filename).unwrap();
  let ret1 = Parser::new(&allocator, &source_text, source_type).parse();
  let CodegenReturn { map, code, .. } = Codegen::new()
    .with_options(CodegenOptions {
      comments: CommentOptions { normal: false, ..CommentOptions::default() },
      source_map_path: Some(filename.into()),
      ..CodegenOptions::default()
    })
    .build(&ret1.program);
  source_joiner.append_source(SourceMapSource::new(code, map.unwrap().into_owned()));

  let filename = "bar.js".to_string();
  let source_text = "const bar = 2; console.log(bar);\n".to_string();
  let ret2: oxc::parser::ParserReturn = Parser::new(&allocator, &source_text, source_type).parse();
  let CodegenReturn { map, code, .. } = Codegen::new()
    .with_options(CodegenOptions {
      source_map_path: Some(filename.into()),
      ..CodegenOptions::default()
    })
    .build(&ret2.program);
  source_joiner.append_source(SourceMapSource::new(code, map.unwrap().into_owned()));

  let (source_text, source_map) = source_joiner.join();

  let mut sourcemap_chain = vec![];

  sourcemap_chain.push(source_map.as_ref().unwrap());

  let filename = "chunk.js".to_string();
  let ret3 = Parser::new(&allocator, &source_text, source_type).parse();
  let CodegenReturn { map, code, .. } = Codegen::new()
    .with_options(CodegenOptions {
      comments: CommentOptions { normal: false, ..CommentOptions::default() },
      source_map_path: Some(filename.into()),
      ..CodegenOptions::default()
    })
    .build(&ret3.program);
  let map = map.unwrap().into_owned();
  sourcemap_chain.push(&map);

  let map = collapse_sourcemaps(&sourcemap_chain);
  assert_eq!(
    SourcemapVisualizer::new(&code, &map).get_text(),
    r#"- foo.js
(0:0) "const " --> (0:0) "const "
(0:6) "foo = " --> (0:6) "foo = "
(0:12) "1; " --> (0:12) "1;\n"
(0:15) "console." --> (1:0) "console."
(0:23) "log(" --> (1:8) "log("
(0:27) "foo" --> (1:12) "foo"
(0:30) ");\n" --> (1:15) ");\n"
- bar.js
(0:0) "const " --> (2:0) "const "
(0:6) "bar = " --> (2:6) "bar = "
(0:12) "2; " --> (2:12) "2;\n"
(0:15) "console." --> (3:0) "console."
(0:23) "log(" --> (3:8) "log("
(0:27) "bar" --> (3:12) "bar"
(0:30) ");\n" --> (3:15) ");\n"
"#
  );
}

#[test]
fn traced_collapse_preserves_null_sources_when_renumbering() {
  let mut map = SourceMap::new(
    None,
    vec![],
    None,
    vec![None, Some("unused.js".into()), Some("used.js".into())],
    vec![None, Some("unused".into()), Some("used".into())],
    vec![Token::new(0, 0, 0, 0, Some(0), None), Token::new(0, 4, 1, 2, Some(2), None)]
      .into_boxed_slice(),
    None,
  );
  map.set_ignore_list(vec![0, 1, 2]);
  let collapsed = collapse_sourcemaps_traced(&[&map]);
  assert_eq!(collapsed.get_sources().collect::<Vec<_>>(), [None, Some("used.js")]);
  assert_eq!(collapsed.get_source_contents().collect::<Vec<_>>(), [None, Some("used")]);
  assert_eq!(collapsed.get_ignore_list(), Some(&[0, 1][..]));
  assert_eq!(
    collapsed.get_tokens().map(|token| token.get_source_id()).collect::<Vec<_>>(),
    [Some(0), Some(1)]
  );
  let encoded = collapsed.to_json_string();
  let decoded = oxc_sourcemap::SourceMap::from_json_string(&encoded).unwrap();
  assert_eq!(decoded.get_sources().collect::<Vec<_>>(), [None, Some("used.js")]);
  assert!(decoded.get_tokens().eq(collapsed.get_tokens()));
}

#[test]
fn test_collapse_sourcemaps_clamps_before_first_token_on_a_line() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut detailed_builder = SourceMapBuilder::default();
  let original_source = detailed_builder.add_source_and_content("original.js", "  target();\n");
  detailed_builder.add_token(0, 2, 0, 2, Some(original_source), None);
  let detailed_map = detailed_builder.into_sourcemap().into_owned();

  let mut coarse_builder = SourceMapBuilder::default();
  let intermediate_source = coarse_builder.add_source_and_content("intermediate.js", "target();\n");
  coarse_builder.add_token(0, 0, 0, 0, Some(intermediate_source), None);
  let coarse_map = coarse_builder.into_sourcemap().into_owned();

  let collapsed = collapse_sourcemaps(&[&detailed_map, &coarse_map]);
  let tokens = collapsed.get_tokens().collect::<Vec<_>>();

  assert_eq!(tokens.len(), 1, "a coarse token before the line's first detailed token must survive");
  assert_eq!((tokens[0].get_dst_line(), tokens[0].get_dst_col()), (0, 0));
  assert_eq!((tokens[0].get_src_line(), tokens[0].get_src_col()), (0, 2));
  assert_eq!(tokens[0].get_source_id(), Some(0));
  assert_eq!(collapsed.get_sources().collect::<Vec<_>>(), [Some("original.js")]);
}

#[test]
fn test_collapse_sourcemaps_preserves_an_explicitly_unmapped_final_boundary() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut detailed_builder = SourceMapBuilder::default();
  let original_source = detailed_builder.add_source_and_content("original.js", "mapped unmapped\n");
  detailed_builder.add_token(0, 0, 0, 0, Some(original_source), None);
  let detailed_map = detailed_builder.into_sourcemap().into_owned();

  let mut final_builder = SourceMapBuilder::default();
  let intermediate_source =
    final_builder.add_source_and_content("intermediate.js", "mapped unmapped\n");
  final_builder.add_token(0, 0, 0, 0, Some(intermediate_source), None);
  final_builder.add_token(0, 5, 0, 0, None, None);
  let final_map = final_builder.into_sourcemap().into_owned();

  let collapsed = collapse_sourcemaps(&[&detailed_map, &final_map]);
  let lookup_table = collapsed.generate_lookup_table();

  assert_eq!(collapsed.get_tokens().count(), 2);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 4).unwrap().get_source_id(), Some(0));
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 5).unwrap().get_source_id(), None);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 9).unwrap().get_source_id(), None);
}

#[test]
fn test_collapse_sourcemaps_preserves_an_explicitly_unmapped_intermediate_boundary() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut detailed_builder = SourceMapBuilder::default();
  let original_source = detailed_builder.add_source_and_content("original.js", "mapped unmapped\n");
  detailed_builder.add_token(0, 0, 0, 0, Some(original_source), None);
  let detailed_map = detailed_builder.into_sourcemap().into_owned();

  let mut intermediate_builder = SourceMapBuilder::default();
  let detailed_source =
    intermediate_builder.add_source_and_content("detailed.js", "mapped unmapped\n");
  intermediate_builder.add_token(0, 0, 0, 0, Some(detailed_source), None);
  intermediate_builder.add_token(0, 5, 0, 0, None, None);
  let intermediate_map = intermediate_builder.into_sourcemap().into_owned();

  let mut outer_builder = SourceMapBuilder::default();
  let intermediate_source =
    outer_builder.add_source_and_content("intermediate.js", "mapped unmapped\n");
  outer_builder.add_token(0, 0, 0, 0, Some(intermediate_source), None);
  outer_builder.add_token(0, 5, 0, 5, Some(intermediate_source), None);
  let outer_map = outer_builder.into_sourcemap().into_owned();

  let collapsed = collapse_sourcemaps(&[&detailed_map, &intermediate_map, &outer_map]);
  let lookup_table = collapsed.generate_lookup_table();

  assert_eq!(collapsed.get_tokens().count(), 2);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 4).unwrap().get_source_id(), Some(0));
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 5).unwrap().get_source_id(), None);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 9).unwrap().get_source_id(), None);
}

/// Test for https://github.com/vitejs/vite/issues/20721
#[test]
fn test_collapse_sourcemaps_preserves_boundary_when_trace_has_no_mapping() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut detailed_builder = SourceMapBuilder::default();
  let original_source = detailed_builder.add_source_and_content("original.js", "mapped\n");
  detailed_builder.add_token(0, 0, 0, 0, Some(original_source), None);
  let detailed_map = detailed_builder.into_sourcemap().into_owned();

  let mut outer_builder = SourceMapBuilder::default();
  let intermediate_source =
    outer_builder.add_source_and_content("intermediate.js", "mapped\ngenerated\n");
  outer_builder.add_token(0, 0, 0, 0, Some(intermediate_source), None);
  outer_builder.add_token(0, 5, 1, 0, Some(intermediate_source), None);
  outer_builder.add_token(0, 6, 1, 1, Some(intermediate_source), None);
  let outer_map = outer_builder.into_sourcemap().into_owned();

  let collapsed = collapse_sourcemaps(&[&detailed_map, &outer_map]);
  let lookup_table = collapsed.generate_lookup_table();

  assert_eq!(collapsed.get_tokens().count(), 2);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 4).unwrap().get_source_id(), Some(0));
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 5).unwrap().get_source_id(), None);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 9).unwrap().get_source_id(), None);
}

#[test]
fn test_collapse_sourcemaps_preserves_leading_unmapped_range_before_mapping() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut detailed_builder = SourceMapBuilder::default();
  let original_source = detailed_builder.add_source_and_content("original.js", "mapped\n");
  detailed_builder.add_token(0, 0, 0, 0, None, None);
  detailed_builder.add_token(0, 5, 0, 0, Some(original_source), None);
  let detailed_map = detailed_builder.into_sourcemap().into_owned();

  let mut outer_builder = SourceMapBuilder::default();
  let intermediate_source =
    outer_builder.add_source_and_content("intermediate.js", "unmapped mapped\n");
  outer_builder.add_token(0, 0, 0, 0, Some(intermediate_source), None);
  outer_builder.add_token(0, 5, 0, 5, Some(intermediate_source), None);
  let outer_map = outer_builder.into_sourcemap().into_owned();

  let collapsed = collapse_sourcemaps(&[&detailed_map, &outer_map]);
  let lookup_table = collapsed.generate_lookup_table();

  assert_eq!(collapsed.get_tokens().count(), 2);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 0).unwrap().get_source_id(), None);
  assert_eq!(collapsed.lookup_token(&lookup_table, 0, 5).unwrap().get_source_id(), Some(0));
}

/// Test for https://github.com/rollup/rollup/issues/5955
#[test]
fn test_collapse_sourcemaps_with_coarse_segments() {
  use oxc_sourcemap::SourceMap;

  fn get_loc(mut pos: usize, code: &str) -> (u32, u32) {
    for (line_idx, line) in code.lines().enumerate() {
      if pos <= line.len() {
        #[expect(clippy::cast_possible_truncation)]
        return (line_idx as u32, pos as u32);
      }
      pos -= line.len() + 1; // +1 for newline
    }
    panic!("position out of bounds");
  }

  let original_code = "import { useEffect } from 'react';

export function App() {
  useEffect(() => {
    console.log('ReplayAnalyze');
  }, []);

  return <div>{'.'}</div>;
}
";
  let transformed_code = r#"import{jsx}from"react/jsx-runtime";import{useEffect}from"react";export function App(){return useEffect((()=>{console.log("ReplayAnalyze")}),[]),jsx("div",{children:"."})}"#;

  // spellchecker:off
  let esbuild_map_json = r#"{
    "version": 3,
    "sources": ["<stdin>"],
    "sourcesContent": ["import { useEffect } from 'react';\n\nexport function App() {\n  useEffect(() => {\n    console.log('ReplayAnalyze');\n  }, []);\n\n  return <div>{'.'}</div>;\n}\n"],
    "mappings": "AAOS;AAPT,SAAS,iBAAiB;AAEnB,gBAAS,MAAM;AACpB,YAAU,MAAM;AACd,YAAQ,IAAI,eAAe;AAAA,EAC7B,GAAG,CAAC,CAAC;AAEL,SAAO,oBAAC,SAAK,eAAI;AACnB;",
    "names": []
  }"#;
  // spellchecker:on
  let esbuild_map = SourceMap::from_json_string(esbuild_map_json).unwrap();

  // spellchecker:off
  let terser_map_json = r#"{
    "version": 3,
    "names": ["jsx", "useEffect", "App", "console", "log", "children"],
    "sources": ["0"],
    "sourcesContent": ["import { jsx } from \"react/jsx-runtime\";\nimport { useEffect } from \"react\";\nexport function App() {\n  useEffect(() => {\n    console.log(\"ReplayAnalyze\");\n  }, []);\n  return /* @__PURE__ */ jsx(\"div\", { children: \".\" });\n}\n"],
    "mappings": "OAASA,QAAW,2BACXC,cAAiB,eACnB,SAASC,MAId,OAHAD,WAAU,KACRE,QAAQC,IAAI,gBAAgB,GAC3B,IACoBJ,IAAI,MAAO,CAAEK,SAAU,KAChD"
  }"#;
  // spellchecker:on
  let terser_map = SourceMap::from_json_string(terser_map_json).unwrap();

  let collapsed = collapse_sourcemaps(&[&esbuild_map, &terser_map]);
  let collapsed_lookup_table = collapsed.generate_lookup_table();

  let generated_loc = get_loc(transformed_code.find("return").unwrap(), transformed_code);
  let original_loc = collapsed
    .lookup_token(&collapsed_lookup_table, generated_loc.0, generated_loc.1)
    .map(|token| (token.get_src_line(), token.get_src_col()));
  assert_eq!(
    original_loc,
    Some(get_loc(original_code.find("return").unwrap(), original_code)),
    "collapsed sourcemap should map 'return' in transformed code back to original source"
  );
}

/// Names introduced only by the last map in the chain must survive collapsing.
#[test]
fn test_collapse_sourcemaps_preserves_last_map_names() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut first_builder = SourceMapBuilder::default();
  let first_source_id =
    first_builder.set_source_and_content("source.ts", "function topLevelDemo() {}");
  first_builder.add_token(0, 0, 0, 0, Some(first_source_id), None);
  first_builder.add_token(0, 9, 0, 9, Some(first_source_id), None);
  let first_map = first_builder.into_sourcemap();

  let mut last_builder = SourceMapBuilder::default();
  let last_source_id =
    last_builder.set_source_and_content("bundle.js", "function topLevelDemo() {}");
  let top_level_demo = last_builder.add_name("topLevelDemo");
  last_builder.add_token(0, 0, 0, 0, Some(last_source_id), None);
  last_builder.add_token(0, 9, 0, 9, Some(last_source_id), Some(top_level_demo));
  let last_map = last_builder.into_sourcemap();

  let collapsed = collapse_sourcemaps(&[&first_map, &last_map]);
  let lookup = collapsed.generate_lookup_table();
  let token =
    collapsed.lookup_source_view_token(&lookup, 0, 9).expect("token at generated position (0:9)");
  assert_eq!(token.get_name().map(AsRef::as_ref), Some("topLevelDemo"));
}

/// In a 3-map chain, a name from a middle map (e.g. an intermediate transform) must survive
/// when neither the first nor the last map names the corresponding position.
#[test]
fn test_collapse_sourcemaps_preserves_middle_map_names() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut first_builder = SourceMapBuilder::default();
  let first_source_id = first_builder.set_source_and_content("source.ts", "const foo = 1");
  first_builder.add_token(0, 6, 0, 6, Some(first_source_id), None);
  let first_map = first_builder.into_sourcemap();

  let mut middle_builder = SourceMapBuilder::default();
  let middle_source_id = middle_builder.set_source_and_content("first.js", "const foo = 1");
  let foo = middle_builder.add_name("foo");
  middle_builder.add_token(0, 6, 0, 6, Some(middle_source_id), Some(foo));
  let middle_map = middle_builder.into_sourcemap();

  let mut last_builder = SourceMapBuilder::default();
  let last_source_id = last_builder.set_source_and_content("middle.js", "const foo = 1");
  last_builder.add_token(0, 6, 0, 6, Some(last_source_id), None);
  let last_map = last_builder.into_sourcemap();

  let collapsed = collapse_sourcemaps(&[&first_map, &middle_map, &last_map]);
  let lookup = collapsed.generate_lookup_table();
  let token =
    collapsed.lookup_source_view_token(&lookup, 0, 6).expect("token at generated position (0:6)");
  assert_eq!(token.get_name().map(AsRef::as_ref), Some("foo"));
}

/// When both maps name a position, prefer the first map's (the earlier original).
#[test]
fn test_collapse_sourcemaps_prefers_first_map_name() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut first_builder = SourceMapBuilder::default();
  let first_source_id =
    first_builder.set_source_and_content("source.ts", "const DEBUG_BUILD = true");
  let debug_build = first_builder.add_name("DEBUG_BUILD");
  first_builder.add_token(0, 6, 0, 6, Some(first_source_id), Some(debug_build));
  let first_map = first_builder.into_sourcemap();

  let mut last_builder = SourceMapBuilder::default();
  let last_source_id =
    last_builder.set_source_and_content("bundle.js", "const DEBUG_BUILD$1 = true");
  let intermediate = last_builder.add_name("DEBUG_BUILD$1");
  last_builder.add_token(0, 6, 0, 6, Some(last_source_id), Some(intermediate));
  let last_map = last_builder.into_sourcemap();

  let collapsed = collapse_sourcemaps(&[&first_map, &last_map]);
  let lookup = collapsed.generate_lookup_table();
  let token =
    collapsed.lookup_source_view_token(&lookup, 0, 6).expect("token at generated position (0:6)");
  assert_eq!(token.get_name().map(AsRef::as_ref), Some("DEBUG_BUILD"));
}

#[test]
fn test_collapse_sourcemaps_traced_drops_unreferenced_sources_and_names() {
  let traced = |json: &str| {
    let map = oxc_sourcemap::SourceMap::from_json_string(json).unwrap();
    collapse_sourcemaps_traced(&[&map]).to_json_string()
  };
  // `b.js` and the name `x` have no token, so they go. The kept items keep their order.
  assert_eq!(
    traced(
      r#"{"version":3,"names":["x","y"],"sources":["a.js","b.js","c.js"],"sourcesContent":["a","b","c"],"mappings":"AAAA,EEAAC"}"#
    ),
    r#"{"version":3,"names":["y"],"sources":["a.js","c.js"],"sourcesContent":["a","c"],"mappings":"AAAA,ECAAA"}"#
  );
  // The only source has a token, but the name `x` still goes.
  assert_eq!(
    traced(
      r#"{"version":3,"names":["x","y"],"sources":["a.js"],"sourcesContent":["a"],"mappings":"AAAAC"}"#
    ),
    r#"{"version":3,"names":["y"],"sources":["a.js"],"sourcesContent":["a"],"mappings":"AAAAA"}"#
  );
  // Everything has a token, so the map stays the same.
  let kept =
    r#"{"version":3,"names":["y"],"sources":["a.js"],"sourcesContent":["a"],"mappings":"AAAAA"}"#;
  assert_eq!(traced(kept), kept);
}

/// The earlier map's name wins, so the later map's name for the same position goes.
#[test]
fn test_collapse_sourcemaps_traced_drops_overridden_names() {
  use oxc_sourcemap::SourceMapBuilder;

  let mut first_builder = SourceMapBuilder::default();
  let first_source_id =
    first_builder.set_source_and_content("source.ts", "const DEBUG_BUILD = true");
  let debug_build = first_builder.add_name("DEBUG_BUILD");
  first_builder.add_token(0, 6, 0, 6, Some(first_source_id), Some(debug_build));
  let first_map = first_builder.into_sourcemap();

  let mut last_builder = SourceMapBuilder::default();
  let last_source_id =
    last_builder.set_source_and_content("bundle.js", "const DEBUG_BUILD$1 = true");
  let intermediate = last_builder.add_name("DEBUG_BUILD$1");
  last_builder.add_token(0, 6, 0, 6, Some(last_source_id), Some(intermediate));
  let last_map = last_builder.into_sourcemap();

  let collapsed = collapse_sourcemaps_traced(&[&first_map, &last_map]);
  assert_eq!(collapsed.get_names().collect::<Vec<_>>(), ["DEBUG_BUILD"]);
  let token = collapsed.get_tokens().last().unwrap();
  assert_eq!((token.get_source_id(), token.get_name_id()), (Some(0), Some(0)));
}

/// Vite's `css-sourcemap` playground reads a Sass map with `"sourceRoot": ""` back through
/// `getCombinedSourcemap`.
#[test]
fn test_collapse_sourcemaps_traced_keeps_single_map_fields() {
  let parse = |json: &str| oxc_sourcemap::SourceMap::from_json_string(json).unwrap().into_owned();
  // Every source has a token, so the map stays the same.
  let kept = parse(
    r#"{"version":3,"sourceRoot":"","names":[],"sources":["a.sass","b.sass"],"sourcesContent":["a","b"],"mappings":"AAAA,ECAA"}"#,
  );
  assert_eq!(collapse_sourcemaps_traced(&[&kept]).to_json_string(), kept.to_json_string());
  // `b.js` has no token, so it goes. `sourceRoot` stays, and `ignoreList` follows the new ids.
  let dropped = collapse_sourcemaps_traced(&[&parse(
    r#"{"version":3,"sourceRoot":"src/","names":[],"sources":["a.js","b.js","c.js"],"sourcesContent":["a","b","c"],"ignoreList":[1,2],"mappings":"AAAA,EEAA"}"#,
  )]);
  assert_eq!(dropped.get_source_root(), Some("src/"));
  assert_eq!(dropped.get_sources().collect::<Vec<_>>(), [Some("a.js"), Some("c.js")]);
  assert_eq!(dropped.get_ignore_list(), Some([1].as_slice()));
  assert_eq!(dropped.get_tokens().last().unwrap().get_source_id(), Some(1));
}

#[test]
fn test_collapse_sourcemaps_traced_beyond_stack_flags() {
  // 70 sources do not fit the 64 stack flags, so the source check takes the heap path.
  let sources: Vec<String> = (0..70).map(|i| format!("s{i}.js")).collect();
  let mut builder = oxc_sourcemap::SourceMapBuilder::default();
  let source_ids: Vec<u32> =
    sources.iter().map(|source| builder.add_source_and_content(source, "")).collect();
  builder.add_name("unused");
  let used = builder.add_name("used");
  builder.add_token(0, 0, 0, 0, Some(source_ids[69]), Some(used));
  let map = builder.into_sourcemap();
  let dropped = collapse_sourcemaps_traced(&[&map]);
  assert_eq!(dropped.get_sources().collect::<Vec<_>>(), [Some("s69.js")]);
  assert_eq!(dropped.get_names().collect::<Vec<_>>(), ["used"]);
  let token = dropped.get_tokens().next().unwrap();
  assert_eq!((token.get_source_id(), token.get_name_id()), (Some(0), Some(0)));
}

/// The fast path stops at the first token that does not trace; the general loop it hands over to
/// must resume the per-line state from the tokens the fast path emitted.
#[test]
fn test_remap_tokens_fast_path_handoff() {
  // `earlier` maps generated line 0 onto source line 5 and has no line 1, so a token on line 1
  // or a token without a source does not trace.
  let earlier = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("a.js".into())],
    vec![None],
    vec![Token::new(0, 0, 5, 1, Some(0), None), Token::new(0, 4, 5, 5, Some(0), None)]
      .into_boxed_slice(),
    None,
  );
  let mapped = |dst_line, dst_col, src_line, src_col| {
    Token::new(dst_line, dst_col, src_line, src_col, Some(0), None)
  };
  let unmapped = |dst_line, dst_col| Token::new(dst_line, dst_col, 0, 0, None, None);
  let remap = |tokens: Vec<Token>| {
    let last_map = SourceMap::new(
      None,
      vec![],
      None,
      vec![Some("b.js".into())],
      vec![None],
      tokens.into_boxed_slice(),
      None,
    );
    let mut interner = NameInterner::empty();
    remap_tokens::<false, false>(
      &last_map,
      &mut [(earlier.lookup_cursor(), 0, 0)],
      0,
      0,
      &mut interner,
    )
    .iter()
    .map(|token| {
      (
        token.get_dst_line(),
        token.get_dst_col(),
        token.get_src_line(),
        token.get_src_col(),
        token.get_source_id(),
      )
    })
    .collect::<Vec<_>>()
  };

  // Every token traces, so the fast path keeps the whole map.
  assert_eq!(
    remap(vec![mapped(0, 0, 0, 0), mapped(0, 2, 0, 2), mapped(0, 6, 0, 6)]),
    [(0, 0, 5, 1, Some(0)), (0, 2, 5, 1, Some(0)), (0, 6, 5, 5, Some(0))]
  );
  // The first token is unmapped, so the hand over is at token 0 and the general loop defers it
  // as the leading unmapped segment.
  assert_eq!(
    remap(vec![unmapped(0, 0), mapped(0, 1, 0, 1), mapped(0, 5, 0, 5)]),
    [(0, 0, 0, 0, None), (0, 1, 5, 1, Some(0)), (0, 5, 5, 5, Some(0))]
  );
  // An unmapped token mid-line terminates the mapped range; the mapped token after it does not
  // start a new leading segment.
  assert_eq!(
    remap(vec![mapped(0, 0, 0, 0), unmapped(0, 3), mapped(0, 6, 0, 6), unmapped(0, 8)]),
    [(0, 0, 5, 1, Some(0)), (0, 3, 0, 0, None), (0, 6, 5, 5, Some(0)), (0, 8, 0, 0, None)]
  );
  // An unmapped token at the start of a new line resets the line state, so it is kept as the
  // leading segment of that line once a later token maps.
  assert_eq!(
    remap(vec![mapped(0, 0, 0, 0), unmapped(1, 0), mapped(1, 4, 0, 4)]),
    [(0, 0, 5, 1, Some(0)), (1, 0, 0, 0, None), (1, 4, 5, 5, Some(0))]
  );
  // Runs of unmapped tokens on one line keep only the segment that starts the range, and a whole
  // unmapped line after the hand over emits nothing.
  assert_eq!(
    remap(vec![
      mapped(0, 0, 0, 0),
      unmapped(0, 2),
      unmapped(0, 4),
      unmapped(1, 0),
      unmapped(1, 2),
      mapped(1, 6, 0, 6),
      unmapped(2, 0),
    ]),
    [(0, 0, 5, 1, Some(0)), (0, 2, 0, 0, None), (1, 0, 0, 0, None), (1, 6, 5, 5, Some(0))]
  );
  // When `first` is the last token, an unmapped token on a new/empty line is dropped while one on
  // the last mapped line still terminates the mapped range.
  assert_eq!(remap(vec![unmapped(0, 0)]), []);
  assert_eq!(
    remap(vec![mapped(0, 0, 0, 0), unmapped(0, 3)]),
    [(0, 0, 5, 1, Some(0)), (0, 3, 0, 0, None)]
  );
  // An empty last map emits nothing.
  assert_eq!(remap(vec![]), []);
  // Without earlier maps every token passes through with its own source position.
  let last_map = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("b.js".into())],
    vec![None],
    vec![mapped(0, 0, 3, 4)].into_boxed_slice(),
    None,
  );
  let mut interner = NameInterner::empty();
  assert_eq!(
    remap_tokens::<false, false>(&last_map, &mut [], 0, 0, &mut interner).first(),
    Some(&Token::new(0, 0, 3, 4, Some(0), None))
  );
}

/// A traced name takes the earliest map that has a valid one, a downstream name carries forward,
/// unreferenced/overridden names are pruned, and out-of-range ids yield `None`.
#[test]
fn test_remap_tokens_traced_names() {
  let earlier = SourceMap::new(
    None,
    vec!["early".into()],
    None,
    vec![Some("a.js".into())],
    vec![None],
    vec![Token::new(0, 0, 1, 0, Some(0), Some(0)), Token::new(0, 10, 1, 10, Some(0), None)]
      .into_boxed_slice(),
    None,
  );
  let last_map = SourceMap::new(
    None,
    vec!["late0".into(), "late1".into()],
    None,
    vec![Some("b.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), Some(0)),
      Token::new(0, 12, 0, 12, Some(0), Some(1)),
      Token::new(0, 20, 0, 20, Some(0), Some(7)),
    ]
    .into_boxed_slice(),
    None,
  );
  let maps = [&earlier, &last_map];
  let mut interner = NameInterner::new(&maps, 3);
  let remapped = remap_tokens::<true, true>(
    &last_map,
    &mut [(earlier.lookup_cursor(), 0, 1)],
    1,
    2,
    &mut interner,
  );
  assert_eq!(remapped.iter().map(Token::get_name_id).collect::<Vec<_>>(), [Some(0), Some(1), None]);
  assert_eq!(interner.collect_owned_names(), [Cow::Borrowed("early"), Cow::Borrowed("late1")]);
}

/// The fast path hands over to the general loop at the first token that does not trace. Together
/// they must emit the same tokens and interned names as one loop that handles every token, and
/// the two-map owned entry point must match `collapse_sourcemaps`.
#[test]
fn test_collapse_remap_matches_general_loop() {
  /// The per-token general loop, as the reference output of `remap_chain`.
  fn reference_remap_chain<'m>(
    sourcemap_chain: &[&'m oxc_sourcemap::SourceMap<'_>],
  ) -> (Box<[Token]>, Vec<Cow<'static, str>>) {
    let (last_map, earlier) = sourcemap_chain.split_last().expect("chain is not empty");
    let mut chain: Vec<_> = earlier.iter().rev().map(|&map| (map.lookup_cursor(), map)).collect();
    let mut names: Vec<Cow<'static, str>> = Vec::new();
    let mut name_map: FxHashMap<&'m str, u32> = FxHashMap::default();
    let mut intern_str = |name: &'m str| -> u32 {
      if let Some(&id) = name_map.get(name) {
        return id;
      }
      let id = u32::try_from(names.len()).unwrap();
      name_map.insert(name, id);
      names.push(owned(name));
      id
    };

    let tokens = last_map.get_tokens();
    let mut remapped = Vec::with_capacity(tokens.size_hint().0);
    let mut dst_line = None;
    let mut has_mapping = false;
    let mut is_mapped = false;
    let mut leading_unmapped = None;
    for token in tokens {
      if dst_line != Some(token.get_dst_line()) {
        dst_line = Some(token.get_dst_line());
        has_mapping = false;
        is_mapped = false;
        leading_unmapped = None;
      }
      let unmapped_token =
        || Token::new(token.get_dst_line(), token.get_dst_col(), 0, 0, None, None);
      let mapped_token = (|| {
        token.get_source_id()?;
        let mut original_token = token;
        let mut name = token.get_name_id().and_then(|id| last_map.get_name(id));
        for (lookup, map) in &mut chain {
          let traced = lookup
            .lookup_token_approx(original_token.get_src_line(), original_token.get_src_col())?;
          traced.get_source_id()?;
          name = traced.get_name_id().and_then(|id| map.get_name(id)).or(name);
          original_token = traced;
        }
        let name_id = name.map(&mut intern_str);
        Some(Token::new(
          token.get_dst_line(),
          token.get_dst_col(),
          original_token.get_src_line(),
          original_token.get_src_col(),
          original_token.get_source_id(),
          name_id,
        ))
      })();
      if let Some(mapped_token) = mapped_token {
        if !has_mapping {
          if let Some(leading_unmapped) = leading_unmapped.take() {
            remapped.push(leading_unmapped);
          }
          has_mapping = true;
        }
        remapped.push(mapped_token);
        is_mapped = true;
      } else if is_mapped {
        remapped.push(unmapped_token());
        is_mapped = false;
      } else if !has_mapping && leading_unmapped.is_none() {
        leading_unmapped = Some(unmapped_token());
      }
    }
    (remapped.into_boxed_slice(), names)
  }

  fn next(seed: &mut u64, bound: u32) -> u32 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    u32::try_from((*seed >> 33) % u64::from(bound)).unwrap()
  }

  // Maps with and without sources and names, with shared/duplicate names across maps, and with
  // mapped, unmapped, and out-of-range ids.
  fn make_map(seed: &mut u64, id: u32) -> SourceMap {
    let source_count = next(seed, 3);
    let name_count = next(seed, 4);
    let names = (0..name_count)
      .map(|i| {
        if next(seed, 2) == 0 {
          Cow::Owned(format!("shared_{}", next(seed, 2)))
        } else {
          Cow::Owned(format!("n{id}_{i}"))
        }
      })
      .collect();
    let sources = (0..source_count).map(|i| Some(Cow::Owned(format!("s{id}_{i}.js")))).collect();
    let contents = (0..source_count).map(|_| Some(Cow::Owned(format!("content {id}")))).collect();
    let mut tokens = Vec::new();
    for line in 0..next(seed, 4) {
      let mut col = next(seed, 3);
      for _ in 0..next(seed, 5) {
        let token = if next(seed, 3) == 0 {
          Token::new(line, col, 0, 0, None, None)
        } else {
          let name_id = if next(seed, 2) == 0 { Some(next(seed, name_count + 2)) } else { None };
          let source_id = next(seed, source_count + 1);
          Token::new(line, col, next(seed, 4), next(seed, 6), Some(source_id), name_id)
        };
        tokens.push(token);
        col += next(seed, 3);
      }
    }
    SourceMap::new(None, names, None, sources, contents, tokens.into_boxed_slice(), None)
  }

  let mut seed = 0x5eed_2026_0000_0001_u64;
  let mut instantiations = 0u8;
  for chain_len in 2_usize..=4 {
    for _ in 0..250 {
      let maps: Vec<SourceMap> =
        (0..chain_len).map(|id| make_map(&mut seed, u32::try_from(id).unwrap())).collect();
      let chain: Vec<&SourceMap> = maps.iter().collect();
      let total_names: usize = maps.iter().map(|map| map.get_names().len()).sum();
      let last_offset: usize = maps[..chain_len - 1].iter().map(|map| map.get_names().len()).sum();

      let (expected_tokens, expected_names) = reference_remap_chain(&chain);
      let (tokens, names) = remap_chain(&chain);
      assert_eq!(tokens, expected_tokens, "chain of {chain_len} maps");
      assert_eq!(names, expected_names, "chain of {chain_len} maps");

      let mode_bit = match (last_offset != 0, total_names != 0) {
        (_, false) => 0,
        (false, true) => 1,
        (true, true) => 2,
      };
      instantiations |= 1 << mode_bit;

      if chain_len == 2 {
        let owned = collapse_two_sourcemaps_owned(maps[0].clone(), maps[1].clone());
        let collapsed = collapse_sourcemaps(&chain);
        assert!(owned.get_tokens().eq(collapsed.get_tokens()));
        assert!(owned.get_names().eq(collapsed.get_names()));
        assert!(owned.get_sources().eq(collapsed.get_sources()));
        assert!(owned.get_source_contents().eq(collapsed.get_source_contents()));
      }

      let traced = collapse_sourcemaps_traced(&chain);
      assert!(traced.get_names().eq(names.iter().map(AsRef::as_ref)));
    }
  }
  assert_eq!(instantiations, 0b111, "every reachable const-generic instantiation is exercised");
}

#[test]
fn test_collapse_prunes_deduplicates_and_guards_name_ids() {
  // 1. Prune dead `$N`/overridden names and deduplicate surviving names across maps.
  let origin = SourceMap::new(
    None,
    vec!["keep".into(), "dead$1".into(), "shared".into()],
    None,
    vec![Some("a.js".into())],
    vec![Some("a".into())],
    vec![
      Token::new(0, 0, 0, 0, Some(0), Some(0)),   // "keep"
      Token::new(0, 5, 0, 5, Some(0), None),      // falls back to second_map
      Token::new(0, 10, 0, 10, Some(0), Some(2)), // "shared"
      Token::new(0, 15, 0, 15, Some(0), None),    // falls back to second_map "shared"
    ]
    .into_boxed_slice(),
    None,
  );
  let second = SourceMap::new(
    None,
    vec!["keep$1".into(), "fallback".into(), "shared".into(), "unused$2".into()],
    None,
    vec![Some("chunk.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), Some(0)), // overridden by origin "keep"
      Token::new(0, 2, 0, 5, Some(0), Some(1)), // keeps "fallback"
      Token::new(0, 4, 0, 10, Some(0), Some(3)), // overridden by origin "shared"
      Token::new(0, 6, 0, 15, Some(0), Some(2)), // dedups with origin "shared"
    ]
    .into_boxed_slice(),
    None,
  );

  for collapsed in [
    collapse_two_sourcemaps_owned(origin.clone(), second.clone()),
    collapse_sourcemaps(&[&origin, &second]),
    collapse_sourcemaps_traced(&[&origin, &second]),
  ] {
    assert_eq!(collapsed.get_names().collect::<Vec<_>>(), ["keep", "fallback", "shared"]);
    assert_eq!(
      collapsed.get_source_view_tokens().map(|t| t.get_name()).collect::<Vec<_>>(),
      [Some("keep"), Some("fallback"), Some("shared"), Some("shared")]
    );
  }

  // 2. Keep fallback `second_map` names when `origin_map` has 0 names (`TRACK_NAMES = false, INTERN_NAMES = true`).
  let nameless_origin = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("a.js".into())],
    vec![Some("a".into())],
    vec![Token::new(0, 0, 0, 0, Some(0), None), Token::new(0, 4, 0, 4, Some(0), None)]
      .into_boxed_slice(),
    None,
  );
  let named_second = SourceMap::new(
    None,
    vec!["unused".into(), "dup".into(), "kept".into(), "dup".into()],
    None,
    vec![Some("chunk.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), Some(1)),
      Token::new(0, 2, 0, 4, Some(0), Some(2)),
      Token::new(0, 4, 0, 4, Some(0), Some(3)),
    ]
    .into_boxed_slice(),
    None,
  );
  for collapsed in [
    collapse_two_sourcemaps_owned(nameless_origin.clone(), named_second.clone()),
    collapse_sourcemaps(&[&nameless_origin, &named_second]),
    collapse_sourcemaps_traced(&[&nameless_origin, &named_second]),
  ] {
    assert_eq!(collapsed.get_names().collect::<Vec<_>>(), ["dup", "kept"]);
    assert_eq!(
      collapsed.get_tokens().map(|t| t.get_name_id()).collect::<Vec<_>>(),
      [Some(0), Some(1), Some(0)]
    );
  }

  // 3. Guard out-of-range `name_id`s in earlier and final maps so they never alias into another map.
  let oor_origin = SourceMap::new(
    None,
    vec!["origin_only".into()],
    None,
    vec![Some("a.js".into())],
    vec![Some("a".into())],
    // `Some(1)` equals `origin_name_count` (i.e. `second_map`'s offset 1) — out of range for `origin`!
    vec![Token::new(0, 0, 0, 0, Some(0), Some(1)), Token::new(0, 5, 0, 5, Some(0), Some(1))]
      .into_boxed_slice(),
    None,
  );
  let oor_second = SourceMap::new(
    None,
    vec!["second_only".into()],
    None,
    vec![Some("chunk.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), None), // earlier oor must NOT alias to "second_only"
      Token::new(0, 2, 0, 5, Some(0), Some(0)), // earlier oor lets valid "second_only" carry forward
      Token::new(0, 4, 0, 5, Some(0), Some(99)), // final oor yields None
    ]
    .into_boxed_slice(),
    None,
  );
  for collapsed in [
    collapse_two_sourcemaps_owned(oor_origin.clone(), oor_second.clone()),
    collapse_sourcemaps(&[&oor_origin, &oor_second]),
    collapse_sourcemaps_traced(&[&oor_origin, &oor_second]),
  ] {
    assert_eq!(collapsed.get_names().collect::<Vec<_>>(), ["second_only"]);
    assert_eq!(
      collapsed.get_source_view_tokens().map(|t| t.get_name()).collect::<Vec<_>>(),
      [None, Some("second_only"), None]
    );
  }
}

#[test]
fn test_trace_single_map_fast_path_and_dedup() {
  let parse = |json: &str| oxc_sourcemap::SourceMap::from_json_string(json).unwrap().into_owned();

  // Untouched fast path (#11176): every source and name used and distinct -> exact JSON preserved.
  let untouched = parse(
    r#"{"version":3,"file":"out.js","sourceRoot":"src/","names":["a","b"],"sources":["a.js"],"sourcesContent":["a"],"ignoreList":[0],"mappings":"AAAAA,KAAAC","debugId":"11111111-1111-4111-8111-111111111111"}"#,
  );
  assert_eq!(
    collapse_sourcemaps_traced(&[&untouched]).to_json_string(),
    untouched.to_json_string()
  );

  // Duplicate names (all referenced) -> deduplicated in original first-occurrence order, fields kept.
  let dup_only = parse(
    r#"{"version":3,"file":"out.js","sourceRoot":"src/","names":["a","b","a"],"sources":["a.js"],"sourcesContent":["a"],"ignoreList":[0],"mappings":"AAAAA,KAAAC,KAAAC","debugId":"22222222-2222-4222-8222-222222222222"}"#,
  );
  let traced_dup = collapse_sourcemaps_traced(&[&dup_only]);
  assert_eq!(traced_dup.get_file(), Some("out.js"));
  assert_eq!(traced_dup.get_source_root(), Some("src/"));
  assert_eq!(traced_dup.get_ignore_list(), Some(&[0][..]));
  assert_eq!(traced_dup.get_debug_id(), Some("22222222-2222-4222-8222-222222222222"));
  assert_eq!(traced_dup.get_names().collect::<Vec<_>>(), ["a", "b"]);
  assert_eq!(
    traced_dup.get_tokens().map(|t| t.get_name_id()).collect::<Vec<_>>(),
    [Some(0), Some(1), Some(0)]
  );

  // Unused + duplicate names -> pruned and deduplicated in original first-occurrence order.
  let unused_and_dup = parse(
    r#"{"version":3,"names":["dead","a","b","a"],"sources":["a.js"],"sourcesContent":["a"],"mappings":"AAAAC,KAAAC,KAAAC"}"#,
  );
  let traced = collapse_sourcemaps_traced(&[&unused_and_dup]);
  assert_eq!(traced.get_names().collect::<Vec<_>>(), ["a", "b"]);
  assert_eq!(
    traced.get_tokens().map(|t| t.get_name_id()).collect::<Vec<_>>(),
    [Some(0), Some(1), Some(0)]
  );

  // Sparse single map (1 live name + 10,000 trailing unused names): output vector capacity stays
  // proportional to live names (1 slot) and tokens keep their unchanged ids.
  let sparse_names: Vec<Cow<'static, str>> = std::iter::once(Cow::Borrowed("live"))
    .chain((0..10_000).map(|i| Cow::Owned(format!("unused_{i}"))))
    .collect();
  let sparse = SourceMap::new(
    None,
    sparse_names,
    None,
    vec![Some("entry.js".into())],
    vec![None],
    vec![Token::new(0, 0, 0, 0, Some(0), Some(0))].into_boxed_slice(),
    None,
  );
  let sparse_parts = collapse_sourcemaps_traced(&[&sparse]).into_parts();
  assert_eq!(sparse_parts.names.as_slice(), ["live"]);
  assert_eq!(sparse_parts.names.capacity(), 1);
  assert_eq!(sparse_parts.tokens[0].get_name_id(), Some(0));

  // Sparse single map with multiple live names that collapse by dedup + trailing unused names.
  let sparse_dup_names: Vec<Cow<'static, str>> =
    [Cow::Borrowed("a"), Cow::Borrowed("a"), Cow::Borrowed("b")]
      .into_iter()
      .chain((0..1_000).map(|i| Cow::Owned(format!("unused_{i}"))))
      .collect();
  let sparse_dup = SourceMap::new(
    None,
    sparse_dup_names,
    None,
    vec![Some("entry.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), Some(0)),
      Token::new(0, 2, 0, 2, Some(0), Some(1)),
      Token::new(0, 4, 0, 4, Some(0), Some(2)),
    ]
    .into_boxed_slice(),
    None,
  );
  let sparse_dup_parts = collapse_sourcemaps_traced(&[&sparse_dup]).into_parts();
  assert_eq!(sparse_dup_parts.names.as_slice(), ["a", "b"]);
  assert_eq!(sparse_dup_parts.names.capacity(), 2);
  assert_eq!(
    sparse_dup_parts.tokens.iter().map(Token::get_name_id).collect::<Vec<_>>(),
    [Some(0), Some(0), Some(1)]
  );

  // Single live name at non-zero index + out-of-range token -> remapped to 0, OOR dropped, cap 1.
  let sparse_shifted = SourceMap::new(
    None,
    vec![Cow::Borrowed("dead0"), Cow::Borrowed("live"), Cow::Borrowed("dead1")],
    None,
    vec![Some("entry.js".into())],
    vec![None],
    vec![Token::new(0, 0, 0, 0, Some(0), Some(1)), Token::new(0, 2, 0, 2, Some(0), Some(99))]
      .into_boxed_slice(),
    None,
  );
  let sparse_shifted_parts = collapse_sourcemaps_traced(&[&sparse_shifted]).into_parts();
  assert_eq!(sparse_shifted_parts.names.as_slice(), ["live"]);
  assert_eq!(sparse_shifted_parts.names.capacity(), 1);
  assert_eq!(
    sparse_shifted_parts.tokens.iter().map(Token::get_name_id).collect::<Vec<_>>(),
    [Some(0), None]
  );

  // Unique live prefix + trailing unused + out-of-range token -> keeps ids, drops OOR, cap 2.
  let sparse_oor = SourceMap::new(
    None,
    vec![Cow::Borrowed("a"), Cow::Borrowed("b"), Cow::Borrowed("dead")],
    None,
    vec![Some("entry.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), Some(0)),
      Token::new(0, 2, 0, 2, Some(0), Some(1)),
      Token::new(0, 4, 0, 4, Some(0), Some(99)),
    ]
    .into_boxed_slice(),
    None,
  );
  let sparse_oor_parts = collapse_sourcemaps_traced(&[&sparse_oor]).into_parts();
  assert_eq!(sparse_oor_parts.names.as_slice(), ["a", "b"]);
  assert_eq!(sparse_oor_parts.names.capacity(), 2);
  assert_eq!(
    sparse_oor_parts.tokens.iter().map(Token::get_name_id).collect::<Vec<_>>(),
    [Some(0), Some(1), None]
  );
}

/// Distinct generated columns mapping to the same original position must stay intact (interpolating
/// consumers like Node's `SourceMap.findOrigin` and reverse lookups depend on them), and duplicate
/// generated columns (`5->A, 5->B`) must keep their exact ordering for subsequent collapses.
#[test]
fn test_collapse_preserves_distinct_dst_col_and_duplicate_col_order() {
  // Case 1: `0->(0,0), 5->(0,0), 10->(0,10)` (`AAAA,KAAA,KAAU`).
  let origin1 = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("orig.js".into())],
    vec![Some("0123456789abcdefghij".into())],
    vec![Token::new(0, 0, 0, 0, Some(0), None), Token::new(0, 10, 0, 10, Some(0), None)]
      .into_boxed_slice(),
    None,
  );
  let second1 = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("mid.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), None),
      Token::new(0, 5, 0, 3, Some(0), None), // traces to (0, 0), same original pos as col 0
      Token::new(0, 10, 0, 10, Some(0), None),
    ]
    .into_boxed_slice(),
    None,
  );
  for collapsed in [
    collapse_two_sourcemaps_owned(origin1.clone(), second1.clone()),
    collapse_sourcemaps(&[&origin1, &second1]),
    collapse_sourcemaps_traced(&[&origin1, &second1]),
  ] {
    assert_eq!(collapsed.to_json().mappings, "AAAA,KAAA,KAAU");
    assert_eq!(
      collapsed
        .get_tokens()
        .map(|t| (t.get_dst_col(), t.get_src_line(), t.get_src_col()))
        .collect::<Vec<_>>(),
      [(0, 0, 0), (5, 0, 0), (10, 0, 10)]
    );
  }

  // Case 2: `0->A, 5->A, 5->B` (`AAAA,KAAA,AAAU`) followed by a second collapse.
  let second2 = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("mid.js".into())],
    vec![None],
    vec![
      Token::new(0, 0, 0, 0, Some(0), None),
      Token::new(0, 5, 0, 3, Some(0), None),  // 5 -> A (0, 0)
      Token::new(0, 5, 0, 10, Some(0), None), // 5 -> B (0, 10)
    ]
    .into_boxed_slice(),
    None,
  );
  let third = SourceMap::new(
    None,
    vec![],
    None,
    vec![Some("out.js".into())],
    vec![None],
    vec![
      Token::new(0, 5, 0, 5, Some(0), None), // exact column 5 -> must trace to A (0, 0)
      Token::new(0, 6, 0, 6, Some(0), None), // column 6 -> must trace to B (0, 10)
    ]
    .into_boxed_slice(),
    None,
  );
  for first_collapse in [
    collapse_two_sourcemaps_owned(origin1.clone(), second2.clone()),
    collapse_sourcemaps(&[&origin1, &second2]),
    collapse_sourcemaps_traced(&[&origin1, &second2]),
  ] {
    assert_eq!(first_collapse.to_json().mappings, "AAAA,KAAA,AAAU");
    let second_collapse = collapse_sourcemaps(&[&first_collapse, &third]);
    assert_eq!(
      second_collapse
        .get_tokens()
        .map(|t| (t.get_dst_col(), t.get_src_line(), t.get_src_col()))
        .collect::<Vec<_>>(),
      [(5, 0, 0), (6, 0, 10)]
    );
  }
}
