use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use arcstr::ArcStr;
use indexmap::IndexSet;
use itertools::Itertools;
use oxc_str::CompactStr;
// TODO: The current implementation for matching imports is enough so far but incomplete. It needs to be refactored
// if we want more enhancements related to exports.
use rolldown_common::{
  EcmaModuleAstUsage, ExportsKind, ImportKind, ImportRecordIdx, ImportRecordMeta, IndexModules,
  LocalExport, MemberExprObjectReferencedType, MemberExprProp, MemberExprRef,
  MemberExprRefResolution, MemberExprWriteKind, Module, ModuleIdx, ModuleType, NamedImport,
  NamespaceAlias, NormalModule, OutputFormat, ResolvedExport, ResolvedImportRecord, Specifier,
  StmtInfoIdx, StmtInfos, StrictMode, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb,
  SymbolRefFlags,
};
use rolldown_error::{
  AmbiguousExternalNamespaceModule, BuildDiagnostic, Diagnostics, EventKindSwitcher,
  NamespaceConflictExporter,
};
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::{
  IndexBitSet,
  ecmascript::{
    is_validate_identifier_name, legitimize_identifier_name,
    none_preserved_keyword_or_global_object_ext,
  },
  index_vec_ext::{IndexVecExt, IndexVecRefExt},
  indexmap::{FxIndexMap, FxIndexSet},
  rayon::{IntoParallelRefIterator, IntoParallelRefMutIterator, ParallelIterator},
};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  SharedOptions,
  types::{
    linking_metadata::{DeferredAccess, LinkingMetadata, LinkingMetadataVec},
    member_read_star_reexport_path::{MemberReadStarReexportPath, StarReexportPath},
  },
  utils::external_import_interop::specifier_needs_interop,
};

use super::{LinkStage, refine_stmt_side_effects::ImportCycles};

fn direct_cjs_reexport_target(module: &NormalModule) -> Option<ModuleIdx> {
  if !module.ast_usage.contains(EcmaModuleAstUsage::DirectCjsReexport) {
    return None;
  }
  let [record] = module.cjs_reexport_import_record_ids.as_slice() else {
    return None;
  };
  module.import_records[*record].resolved_module
}

/// Follow pure `module.exports = require(...)` chains to the module that produces
/// the exports object. Returns `None` on cycles, external targets, or unresolved records.
fn resolve_direct_cjs_reexport_target(
  modules: &IndexModules,
  idx: ModuleIdx,
) -> Option<&NormalModule> {
  let mut slow = modules[idx].as_normal()?;
  let Some(next) = direct_cjs_reexport_target(slow) else {
    return Some(slow);
  };
  let mut fast = modules[next].as_normal()?;
  loop {
    let Some(next_fast) = direct_cjs_reexport_target(fast) else {
      return Some(fast);
    };
    fast = modules[next_fast].as_normal()?;
    if fast.idx == slow.idx {
      return None;
    }
    let Some(next_fast) = direct_cjs_reexport_target(fast) else {
      return Some(fast);
    };
    fast = modules[next_fast].as_normal()?;
    let next_slow = direct_cjs_reexport_target(slow)?;
    slow = modules[next_slow].as_normal()?;
    if fast.idx == slow.idx {
      return None;
    }
  }
}

/// Single-target CommonJS re-export that contributes no marker, default, or
/// property-alias interop facts of its own, so `has_conditional_cjs_default_non_direct`
/// can safely compress chains through it.
fn neutral_cjs_reexport_target(module: &NormalModule) -> Option<ModuleIdx> {
  if !module.exports_kind.is_commonjs()
    || !module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport)
    || module.ast_usage.intersects(
      EcmaModuleAstUsage::SeparateCjsDefault
        | EcmaModuleAstUsage::ConditionalCjsDefault
        | EcmaModuleAstUsage::EsModuleFlag
        | EcmaModuleAstUsage::MayHaveCjsEsModule
        | EcmaModuleAstUsage::MayHaveCjsDefault
        | EcmaModuleAstUsage::CjsDefaultOverwrittenWithSelf,
    )
    || module.ecma_view.cjs_prop_alias_usage.is_some()
  {
    return None;
  }
  let [rec_idx] = module.cjs_reexport_import_record_ids.as_slice() else {
    return None;
  };
  module.import_records[*rec_idx].resolved_module
}

struct CjsSelfAliasComponents<'a> {
  cjs_reexport_adj: FxHashMap<ModuleIdx, smallvec::SmallVec<[ModuleIdx; 2]>>,
  module_component: FxHashMap<ModuleIdx, usize>,
  component_self_aliased_props: Vec<FxHashSet<&'a str>>,
  /// For each component, `Some(leaf)` when every module in the component is CommonJS,
  /// `leaf` is the unique `CjsWritableDefault` non-reexport leaf, and every re-exporter in the
  /// component unconditionally forwards without altering callables or escaping properties.
  component_safe_receiver_leaf: Vec<Option<ModuleIdx>>,
  has_non_default_self_alias: bool,
  has_cjs_reexport_to_esm: bool,
  barrel_self_aliased_props: FxHashMap<ModuleIdx, FxHashSet<&'a str>>,
  cjs_esm_bridge_self_aliased_props: FxHashMap<ModuleIdx, FxHashSet<&'a str>>,
}

/// Link-pass cache shared across Rayon workers in `resolve_member_expr_refs` so
/// repeated member reads and distinct guarded roots sharing a long CommonJS
/// re-export suffix resolve each hop once instead of O(M × D) or O(R × D).
struct CjsReexportInteropCache {
  /// `CHAIN_UNCOMPUTED` = uncomputed, `CHAIN_NONE` = cycle/external/unresolved,
  /// otherwise the terminal `ModuleIdx::raw()` of a pure `DirectCjsReexport` chain.
  direct_targets: Vec<AtomicU32>,
  /// `CHAIN_UNCOMPUTED` = uncomputed, `CHAIN_NONE` = pure neutral cycle,
  /// otherwise the first non-neutral (or external) `ModuleIdx::raw()` reached
  /// through single-target neutral `IsCjsReexport` hops.
  neutral_targets: Vec<AtomicU32>,
  /// Cached result of `has_conditional_cjs_default_non_direct`:
  /// `0` = uncomputed, `1` = false, `2` = true.
  non_direct_conditional_defaults: Vec<AtomicU8>,
  /// Modules whose shared CommonJS exports object can be mutated or have its descriptors
  /// altered by another consumer outside the analyzed re-export chain. `None` disables the
  /// writable-default self-override shortcut completely (e.g. `preserveModules`, dev/HMR,
  /// or when no module sets `CjsDefaultOverwrittenWithSelf`).
  externally_mutable_cjs_exports: Option<IndexBitSet<ModuleIdx>>,
}

const CHAIN_UNCOMPUTED: u32 = u32::MAX;
const CHAIN_NONE: u32 = u32::MAX - 1;
const COND_UNCOMPUTED: u8 = 0;
const COND_FALSE: u8 = 1;
const COND_TRUE: u8 = 2;

impl CjsReexportInteropCache {
  fn new(
    module_count: usize,
    externally_mutable_cjs_exports: Option<IndexBitSet<ModuleIdx>>,
  ) -> Self {
    debug_assert!(module_count < CHAIN_NONE as usize);
    Self {
      direct_targets: (0..module_count).map(|_| AtomicU32::new(CHAIN_UNCOMPUTED)).collect(),
      neutral_targets: (0..module_count).map(|_| AtomicU32::new(CHAIN_UNCOMPUTED)).collect(),
      non_direct_conditional_defaults: (0..module_count)
        .map(|_| AtomicU8::new(COND_UNCOMPUTED))
        .collect(),
      externally_mutable_cjs_exports,
    }
  }

  fn can_override_writable_default(&self, idx: ModuleIdx) -> bool {
    self.externally_mutable_cjs_exports.as_ref().is_some_and(|set| !set.has_bit(idx))
  }

  fn resolve_chain_target(
    slots: &[AtomicU32],
    modules: &IndexModules,
    idx: ModuleIdx,
    keep_external: bool,
    next_hop: impl Fn(&NormalModule) -> Option<ModuleIdx>,
  ) -> Option<ModuleIdx> {
    match slots[idx.index()].load(Ordering::Relaxed) {
      CHAIN_UNCOMPUTED => {}
      CHAIN_NONE => return None,
      raw => return Some(ModuleIdx::from_raw(raw)),
    }
    let mut path = smallvec::SmallVec::<[ModuleIdx; 8]>::new();
    let mut visited: Option<FxHashSet<ModuleIdx>> = None;
    let mut cur = idx;
    let encoded = loop {
      match slots[cur.index()].load(Ordering::Relaxed) {
        CHAIN_UNCOMPUTED => {}
        cached => break cached,
      }
      let Some(m) = modules[cur].as_normal() else {
        break if keep_external { cur.raw() } else { CHAIN_NONE };
      };
      let Some(next) = next_hop(m) else {
        break cur.raw();
      };
      let is_cycle = if let Some(set) = &mut visited {
        !set.insert(cur)
      } else if path.contains(&cur) {
        true
      } else {
        if path.len() == 8 {
          let mut set = FxHashSet::default();
          set.extend(path.iter().copied());
          set.insert(cur);
          visited = Some(set);
        }
        false
      };
      if is_cycle {
        break CHAIN_NONE;
      }
      path.push(cur);
      cur = next;
    };
    for node in path {
      slots[node.index()].store(encoded, Ordering::Relaxed);
    }
    (encoded != CHAIN_NONE).then(|| ModuleIdx::from_raw(encoded))
  }

  fn resolve_direct_target<'a>(
    &self,
    modules: &'a IndexModules,
    idx: ModuleIdx,
  ) -> Option<&'a NormalModule> {
    let module = modules[idx].as_normal()?;
    if !module.ast_usage.contains(EcmaModuleAstUsage::DirectCjsReexport) {
      return Some(module);
    }
    let target = Self::resolve_chain_target(
      &self.direct_targets,
      modules,
      idx,
      false,
      direct_cjs_reexport_target,
    )?;
    modules[target].as_normal()
  }

  fn resolve_neutral_target(&self, modules: &IndexModules, idx: ModuleIdx) -> Option<ModuleIdx> {
    let Some(module) = modules[idx].as_normal() else {
      return Some(idx);
    };
    if neutral_cjs_reexport_target(module).is_none() {
      return Some(idx);
    }
    Self::resolve_chain_target(
      &self.neutral_targets,
      modules,
      idx,
      true,
      neutral_cjs_reexport_target,
    )
  }
}

fn resolve_direct_cjs_reexport_target_cached<'a>(
  modules: &'a IndexModules,
  idx: ModuleIdx,
  cache: Option<&CjsReexportInteropCache>,
) -> Option<&'a NormalModule> {
  if let Some(cache) = cache {
    cache.resolve_direct_target(modules, idx)
  } else {
    resolve_direct_cjs_reexport_target(modules, idx)
  }
}

/// The import record owns the interop mode, even when a barrel renames the default.
pub(super) fn has_separate_cjs_default(
  modules: &IndexModules,
  ns: SymbolRef,
  target: ModuleIdx,
) -> bool {
  has_separate_cjs_default_cached(modules, ns, target, None)
}

fn has_separate_cjs_default_cached(
  modules: &IndexModules,
  ns: SymbolRef,
  target: ModuleIdx,
  cache: Option<&CjsReexportInteropCache>,
) -> bool {
  resolve_direct_cjs_reexport_target_cached(modules, target, cache)
    .is_some_and(|m| m.ast_usage.contains(EcmaModuleAstUsage::SeparateCjsDefault))
    && modules[ns.owner]
      .as_normal()
      .is_some_and(|m| !m.should_consider_node_esm_spec_for_static_import())
}

#[derive(Clone, Debug)]
struct ImportTracker {
  pub importer: ModuleIdx,
  pub importee: ModuleIdx,
  pub imported: Specifier,
  pub imported_as: SymbolRef,
}

/// A namespace-member read that statically resolved through re-export hops: the reading statement,
/// the resolved binding, and every (module, export) step the chain went through. Strict-only.
type MemberReadConsumption = (StmtInfoIdx, SymbolRef, Vec<(ModuleIdx, CompactStr)>);

#[derive(Debug)]
pub struct MatchingContext {
  tracker_stack: Vec<ImportTracker>,
}

impl MatchingContext {
  fn current_tracker(&self) -> &ImportTracker {
    self.tracker_stack.last().expect("tracker_stack is not empty")
  }
}

#[derive(Debug, Eq)]
pub struct MatchImportKindNormal {
  symbol: SymbolRef,
  reexports: Vec<SymbolRef>,
}

pub enum RelationWithCommonjs {
  Commonjs,
  IndirectDependOnCommonjs,
}

impl PartialEq for MatchImportKindNormal {
  fn eq(&self, other: &Self) -> bool {
    self.symbol == other.symbol
  }
}

// Must agree with the `PartialEq` above: `reexports` is deliberately excluded from both, so that
// two resolutions of the same symbol hash and compare as one.
impl Hash for MatchImportKindNormal {
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.symbol.hash(state);
  }
}

/// Bookkeeping for a collected star branch so it can be promoted if the primary path turns out to
/// be a cycle: the outer re-export hops accumulated up to the collection point, the branch's own
/// export symbol, and where the branch was collected — the star-exporting module (and the name
/// requested there) whose cached `resolved_exports` winner points into the cycle.
#[derive(Debug)]
struct StarBranchPromotion {
  reexports_prefix: Vec<SymbolRef>,
  export: SymbolRef,
  star_module: ModuleIdx,
  imported: Specifier,
}

/// Non-cycle star branches keyed by resolution, in collection order.
type DedupedStarBranches = FxIndexMap<MatchImportKind, StarBranchPromotion>;

#[derive(Debug, PartialEq, Eq, Hash)]
#[expect(clippy::box_collection)]
pub enum MatchImportKind {
  // "sourceIndex" and "ref" are in use
  Normal(MatchImportKindNormal),
  // "namespaceRef" and "alias" are in use
  Namespace {
    namespace_ref: SymbolRef,
  },
  // Both "matchImportNormal" and "matchImportNamespace"
  NormalAndNamespace {
    namespace_ref: SymbolRef,
    alias: CompactStr,
  },
  /// The import could not be evaluated due to a cycle; carries where it was detected so
  /// CIRCULAR_REEXPORT can be reported if no other branch resolves the binding.
  Cycle {
    importer: ModuleIdx,
    imported: Specifier,
  },
  // The import resolved to multiple symbols via "export * from"
  Ambiguous {
    symbol_ref: SymbolRef,
    potentially_ambiguous_symbol_refs: Box<Vec<SymbolRef>>,
  },
  /// Resolution reached an import record that lazy barrel skipped, so the binding is unknown.
  /// Linked like `Normal` to `symbol`, the import symbol where resolution stopped.
  /// `check_lazy_barrel_uncertain_bindings` requires it to be unused.
  LazyBarrelUnknown(MatchImportKindNormal),
  /// The resolved `export *` candidates agree on `symbol`, but one that lazy barrel skipped may
  /// not, so the export may be ambiguous. Compared like `Normal` against other candidates, and
  /// like `LazyBarrelUnknown` it must stay unused.
  LazyBarrelMaybeAmbiguous(MatchImportKindNormal),
  NoMatch,
}

impl MatchImportKind {
  fn kind_name(&self) -> &'static str {
    match self {
      Self::Normal(_) => "normal",
      Self::Namespace { .. } => "namespace",
      Self::NormalAndNamespace { .. } => "normal-and-namespace",
      Self::Cycle { .. } => "cycle",
      Self::Ambiguous { .. } => "ambiguous",
      Self::LazyBarrelUnknown(_) => "lazy-barrel-unknown",
      Self::LazyBarrelMaybeAmbiguous(_) => "lazy-barrel-maybe-ambiguous",
      Self::NoMatch => "no-match",
    }
  }

  fn is_lazy_barrel_uncertain(&self) -> bool {
    matches!(self, Self::LazyBarrelUnknown(_) | Self::LazyBarrelMaybeAmbiguous(_))
  }

  /// The `Normal` binding of a resolution, including one a skipped candidate may contradict.
  fn normal_binding(&self) -> Option<&MatchImportKindNormal> {
    match self {
      Self::Normal(normal) | Self::LazyBarrelMaybeAmbiguous(normal) => Some(normal),
      _ => None,
    }
  }

  /// The symbol a resolution binds to, if it has one. Used to describe a resolution when reporting
  /// an ambiguous export.
  fn bound_symbol(&self) -> Option<SymbolRef> {
    match *self {
      MatchImportKind::Normal(MatchImportKindNormal { symbol, .. })
      | MatchImportKind::LazyBarrelMaybeAmbiguous(MatchImportKindNormal { symbol, .. }) => {
        Some(symbol)
      }
      MatchImportKind::Namespace { namespace_ref }
      | MatchImportKind::NormalAndNamespace { namespace_ref, .. } => Some(namespace_ref),
      MatchImportKind::Cycle { .. }
      | MatchImportKind::Ambiguous { .. }
      | MatchImportKind::LazyBarrelUnknown(_)
      | MatchImportKind::NoMatch => None,
    }
  }
}

#[derive(Debug)]
pub enum ImportStatus {
  /// The imported file has no matching export
  NoMatch,

  /// No loaded module exports the name, but an `export *` record that lazy barrel skipped may.
  MaybeInSkippedStarExport,

  /// The imported file has a matching export
  Found {
    // owner: NormalModuleId,
    symbol: SymbolRef,
    potentially_ambiguous_export_star_refs: Vec<SymbolRef>,
  },

  /// The imported file is CommonJS and has unknown exports
  CommonJS,

  /// The import is missing but there is a dynamic fallback object
  DynamicFallback {
    namespace_ref: SymbolRef,
  },

  DynamicFallbackWithCommonjsReference {
    namespace_ref: SymbolRef,
    commonjs_symbol: SymbolRef,
  },

  /// The imported file is external and has unknown exports
  External(SymbolRef),
}

impl ImportStatus {
  fn kind_name(&self) -> &'static str {
    match self {
      Self::NoMatch => "no-match",
      Self::MaybeInSkippedStarExport => "maybe-in-skipped-star-export",
      Self::Found { .. } => "found",
      Self::CommonJS => "commonjs",
      Self::DynamicFallback { .. } => "dynamic-fallback",
      Self::DynamicFallbackWithCommonjsReference { .. } => {
        "dynamic-fallback-with-commonjs-reference"
      }
      Self::External(_) => "external",
    }
  }
}

/// A binding of an external module, as an `export *` candidate resolves to it.
///
/// `ResolveExport` treats candidates as one export when they resolve to the same
/// `(module, binding name)`. Bindings declared in the bundle are told apart by their canonical
/// symbol, but an external module declares none: every module importing from it keeps a local
/// binding of its own (see `bind_imports_and_exports`). Two such bindings are the same one exactly
/// when they import the same name from the same external module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ExternalBinding<'a> {
  module: ModuleIdx,
  /// `None` is the namespace object (`import * as ns from 'ext'`).
  imported: Option<&'a str>,
}

impl<'a> ExternalBinding<'a> {
  /// The external binding `symbol_ref` stands for, if any. That is either:
  /// - a module's own import of an external module: `import { a } from 'ext'`, or the binding
  ///   behind `export { a } from 'ext'`
  /// - the external module's namespace object, which a namespace import links to when the output
  ///   format doesn't keep ESM imports
  fn of(modules: &'a IndexModules, symbol_ref: SymbolRef) -> Option<Self> {
    let owner = match &modules[symbol_ref.owner] {
      Module::External(external) => {
        return (external.namespace_ref == symbol_ref)
          .then_some(Self { module: symbol_ref.owner, imported: None });
      }
      Module::Normal(owner) => owner,
    };
    let named_import = owner.named_imports.get(&symbol_ref)?;
    let module = owner.import_records[named_import.record_idx].resolved_module?;
    modules[module].is_external().then(|| Self {
      module,
      imported: match &named_import.imported {
        Specifier::Star => None,
        Specifier::Literal(name) => Some(name.as_str()),
      },
    })
  }
}

/// What an `export *` candidate resolves to once imports are bound, compared the way
/// `ResolveExport` compares candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ResolvedBinding<'a> {
  External(ExternalBinding<'a>),
  /// Any other binding, identified by its canonical symbol.
  Symbol(SymbolRef),
}

impl<'a> ResolvedBinding<'a> {
  fn of(modules: &'a IndexModules, symbols: &SymbolRefDb, symbol_ref: SymbolRef) -> Self {
    let canonical_ref = symbols.canonical_ref_for(symbol_ref);
    ExternalBinding::of(modules, canonical_ref).map_or(Self::Symbol(canonical_ref), Self::External)
  }
}

impl LinkStage<'_> {
  /// Rewrites eligible dynamic ESM barrels (`export * from './cjs.cjs'`) into explicit named
  /// re-exports before `determine_side_effects` so the first side-effect pass sees `IsExportStar`
  /// already cleared and `bind_imports_and_exports` sees accurate verdicts without triggering a
  /// second whole-graph propagation. Runs after `wrap_modules` has recorded `has_dynamic_exports`
  /// so imports retain the full interface and skip namespace extraction.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn normalize_dynamic_cjs_star_reexports(&mut self) {
    // These gates keep synthesized exports on the dynamic entry file. Keep dynamic exports
    // enabled so imports retain the full interface and skip namespace extraction.
    if !matches!(self.options.format, OutputFormat::Esm)
      || self.options.code_splitting.is_disabled()
      || self.options.has_manual_code_splitting_groups()
      || self.options.preserve_modules
    {
      return;
    }

    for (&idx, entries) in &self.entries {
      let Some(entry) = self.module_table[idx].as_normal() else { continue };
      let Ok((rec_idx, importee)) = entry.star_export_records().exactly_one() else { continue };
      let Some(dependency) = self.module_table[importee].as_normal() else { continue };
      if entry.exports_kind != ExportsKind::Esm
        || !entry.importers_idx.is_empty()
        || entries.iter().any(|entry| !entry.kind.is_dynamic_import())
        || dependency.exports_kind != ExportsKind::CommonJs
        // Other code that reaches the CommonJS module, through an entry or another importer, can
        // change its exports after Node reads them and before the bundle does.
        || self.entries.contains_key(&importee)
        || dependency.importers_idx.iter().any(|&importer| importer != idx)
      {
        continue;
      }
      let names: Vec<_> = dependency
        .cjs_literal_export_names
        .iter()
        .filter(|&name| name != "default" && !entry.named_exports.contains_key(name))
        .cloned()
        .collect();
      if names.is_empty() {
        continue;
      }
      let entry = self.module_table[idx].as_normal_mut().unwrap();
      let record = &mut entry.import_records[rec_idx];
      record.meta.toggle(ImportRecordMeta::IsExportStar | ImportRecordMeta::CjsStarNamedExports);
      for name in names {
        // Strict mode code cannot declare `eval` or `arguments`.
        let binding_name = match name.as_str() {
          "eval" | "arguments" => Cow::Owned(format!("_{name}")),
          _ => legitimize_identifier_name(&name),
        };
        let binding = self.symbols.create_facade_root_symbol_ref(idx, &binding_name);
        let import = NamedImport {
          imported: Specifier::Literal(name.clone()),
          span_imported: oxc::span::SPAN,
          imported_as: binding,
          record_idx: rec_idx,
        };
        let export =
          LocalExport { span: oxc::span::SPAN, referenced: binding, came_from_commonjs: false };
        entry.named_imports.insert(binding, import);
        entry.named_exports.insert(name, export);
      }
    }
  }

  /// Notices:
  /// - For external import like
  /// ```js
  /// // main.js
  /// import { a } from 'external';
  ///
  /// // foo.js
  /// import { a } from 'external';
  /// export { a }
  /// ```
  ///
  /// Unlike import from normal modules, the imported variable deosn't have a place that declared the variable. So we consider `import { a } from 'external'` in `foo.js` as the declaration statement of `a`.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn bind_imports_and_exports(&mut self) {
    // Initialize `resolved_exports` to prepare for matching imports with exports
    self.metas.par_iter_mut_enumerated().for_each(|(module_id, meta)| {
      let Module::Normal(module) = &self.module_table[module_id] else {
        return;
      };
      let mut resolved_exports = module
        .named_exports
        .iter()
        .map(|(name, local)| {
          (name.clone(), ResolvedExport::new(local.referenced, local.came_from_commonjs))
        })
        .collect::<FxHashMap<_, _>>();

      // Strict initialization routing and retained-path tracking share this star-export origin map.
      let mut star_export_record_by_name =
        self.options.is_strict_execution_order_enabled().then(FxHashMap::default);
      if module.has_star_export() || module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
        Self::add_exports_for_export_star(
          &self.module_table.modules,
          &mut resolved_exports,
          star_export_record_by_name.as_mut(),
          module_id,
          None,
        );
      }
      meta.resolved_exports = resolved_exports;
      meta.star_export_record_by_name = star_export_record_by_name.unwrap_or_default();
    });
    let side_effects_modules = self
      .module_table
      .modules
      .iter_enumerated()
      .filter(|(_, item)| item.side_effects().has_side_effects())
      .map(|(idx, _)| idx)
      .collect::<FxHashSet<ModuleIdx>>();
    let mut normal_symbol_exports_chain_map = FxHashMap::default();
    let mut binding_ctx = BindImportsAndExportsContext {
      index_modules: &self.module_table.modules,
      import_cycles: &self.import_cycles,
      metas: &mut self.metas,
      symbol_db: &mut self.symbols,
      options: self.options,
      diagnostics: Diagnostics::new(),
      external_import_binding_merger: FxHashMap::default(),
      side_effects_modules: &side_effects_modules,
      normal_symbol_exports_chain_map: &mut normal_symbol_exports_chain_map,
      star_reexport_records_by_imported_symbol: &mut self.star_reexport_records_by_imported_symbol,
      external_import_namespace_merger: FxHashMap::default(),
      lazy_barrel_uncertain_bindings: Vec::new(),
      external_import_source_merger: FxHashMap::default(),
    };
    self.module_table.modules.iter().for_each(|module| {
      binding_ctx.match_imports_with_exports(module.idx());
    });

    self.diagnostics.extend(binding_ctx.diagnostics);
    self.lazy_barrel_uncertain_bindings = binding_ctx.lazy_barrel_uncertain_bindings;

    self.external_import_namespace_merger = binding_ctx.external_import_namespace_merger;
    self.external_import_source_merger = binding_ctx.external_import_source_merger;

    for (module_idx, map) in &binding_ctx.external_import_binding_merger {
      // `map` is a `FxHashMap` with randomized iteration order. Facade symbols must be created
      // deterministically, but only an external imported under more than one name has anything to
      // order — so sort by name only in that (rare) case and skip the work otherwise.
      // `sort_unstable_by` is fine here: the names are `FxHashMap` keys, so they're unique and
      // there are no ties for a stable sort to preserve.
      let mut entries = map.iter().collect::<Vec<_>>();
      if entries.len() > 1 {
        entries.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
      }
      for (key, symbol_set) in entries {
        let name = if key.as_str() == "default" {
          // The default export has no intrinsic name, so we derive one from the local names that
          // import it. `symbol_set` collects them in non-deterministic module-load order, so pick
          // the candidate with the smallest `(exec_order, name)`: `exec_order` is a deterministic
          // `u32` assigned by `sort_modules` (which runs before this stage), so the chosen name is
          // stable across builds and the comparison is a cheap integer compare. This also matches
          // how the sibling `external_import_namespace_merger` is ordered (by `exec_order` in
          // `code_splitting.rs`).
          let key = symbol_set
            .iter()
            .min_by_key(|&&symbol_ref| {
              (
                self.module_table.modules[symbol_ref.owner].exec_order(),
                symbol_ref.name(&self.symbols),
              )
            })
            .map_or_else(|| key.clone(), |sym_ref| sym_ref.name(&self.symbols).into());
          Cow::Owned(key)
        } else if is_validate_identifier_name(key.as_str()) {
          Cow::Borrowed(key)
        } else {
          let legal_name = legitimize_identifier_name(key);
          Cow::Owned(legal_name.as_ref().into())
        };
        let target_symbol = self.symbols.create_facade_root_symbol_ref(*module_idx, &name);
        for symbol_ref in symbol_set {
          self.symbols.link(*symbol_ref, target_symbol);
        }
      }
    }

    self.register_shimmed_exports();
    if self.options.shim_missing_exports {
      self.shim_missing_namespace_exports();
    }

    self.metas.par_iter_mut().for_each(|meta| {
      let mut sorted_and_non_ambiguous_resolved_exports = vec![];
      'next_export: for (exported_name, resolved_export) in &meta.resolved_exports {
        if let Some(potentially_ambiguous_symbol_refs) =
          &resolved_export.potentially_ambiguous_symbol_refs
        {
          let modules = &self.module_table.modules;
          let main_binding =
            ResolvedBinding::of(modules, &self.symbols, resolved_export.symbol_ref);

          for ambiguous_ref in potentially_ambiguous_symbol_refs.iter() {
            if ResolvedBinding::of(modules, &self.symbols, *ambiguous_ref) != main_binding {
              continue 'next_export;
            }
          }
        }
        sorted_and_non_ambiguous_resolved_exports
          .push((exported_name.clone(), resolved_export.came_from_commonjs));
      }
      sorted_and_non_ambiguous_resolved_exports.sort_unstable();
      meta.sorted_and_non_ambiguous_resolved_exports =
        FxIndexMap::from_iter(sorted_and_non_ambiguous_resolved_exports);
    });
    if self.options.checks.contains(EventKindSwitcher::NamespaceConflict) {
      self.detect_namespace_conflicts();
    }
    self.record_namespace_consumed_star_reexport_paths();
    let exposed = self.update_cjs_module_meta();
    self.resolve_member_expr_refs(&side_effects_modules, &normal_symbol_exports_chain_map, exposed);
    self.normal_symbol_exports_chain_map = normal_symbol_exports_chain_map;
  }

  /// Lazy barrel skips a record only when no name is requested through it, so imports whose
  /// binding is uncertain must be unused after tree shaking. A used one means the loader missed a
  /// module; fail the build rather than emit a dangling reference.
  pub(super) fn check_lazy_barrel_uncertain_bindings(&mut self) {
    debug_assert!(
      self.flat_options.is_lazy_barrel_enabled() || self.lazy_barrel_uncertain_bindings.is_empty(),
      "only lazy barrel skips import records"
    );
    let mut reported = FxHashSet::default();
    for &imported_as in &self.lazy_barrel_uncertain_bindings {
      // Check the import, not its canonical symbol: an uncertain import can be linked to a real
      // declaration that other imports use. Any import linked to a dangling binding is in this
      // list itself.
      if !self.used_symbol_refs_builder.contains(&imported_as) {
        continue;
      }
      // Report each dangling binding once; imports along a re-export chain share it.
      if !reported.insert(self.symbols.canonical_ref_for(imported_as)) {
        continue;
      }
      let Module::Normal(module) = &self.module_table[imported_as.owner] else {
        continue;
      };
      let named_import = &module.named_imports[&imported_as];
      self.diagnostics.push(BuildDiagnostic::lazy_barrel_unloaded_binding(
        module.id.to_string(),
        module.stable_id.to_string(),
        module.source.clone(),
        module.import_records[named_import.record_idx].module_request.to_string(),
        named_import.imported.to_string(),
        named_import.span_imported,
      ));
    }
  }

  fn detect_namespace_conflicts(&mut self) {
    let mut conflicts: FxHashMap<(CompactStr, Vec<ResolvedBinding<'_>>), (u32, ModuleIdx)> =
      FxHashMap::default();
    for (module_idx, meta) in self.metas.iter_enumerated() {
      if meta.resolved_exports.len() == meta.sorted_and_non_ambiguous_resolved_exports.len() {
        continue;
      }
      let Module::Normal(module) = &self.module_table[module_idx] else {
        continue;
      };
      for (export_name, resolved_export) in &meta.resolved_exports {
        let Some(potentially_ambiguous_symbol_refs) =
          &resolved_export.potentially_ambiguous_symbol_refs
        else {
          continue;
        };
        let mut bindings = std::iter::once(resolved_export.symbol_ref)
          .chain(potentially_ambiguous_symbol_refs.iter().copied())
          .map(|symbol_ref| {
            ResolvedBinding::of(&self.module_table.modules, &self.symbols, symbol_ref)
          })
          .collect::<Vec<_>>();
        bindings.sort_unstable();
        bindings.dedup();
        if bindings.len() < 2 {
          continue;
        }
        // Only a declaration or an external module's binding is known to differ from the others.
        // A binding still held by an import (e.g. of a CommonJS module's export) may be the same.
        let all_bound_known = bindings.iter().all(|binding| match binding {
          ResolvedBinding::External(_) => true,
          ResolvedBinding::Symbol(canonical_ref) => match &self.module_table[canonical_ref.owner] {
            Module::Normal(owner) => !owner.named_imports.contains_key(canonical_ref),
            Module::External(_) => false,
          },
        });
        if !all_bound_known {
          continue;
        }
        let candidate = (module.exec_order, module_idx);
        conflicts
          .entry((export_name.clone(), bindings))
          .and_modify(|best| *best = (*best).min(candidate))
          .or_insert(candidate);
      }
    }

    let mut conflicts = conflicts.into_iter().collect::<Vec<_>>();
    conflicts.sort_unstable_by(|((a_name, _), a_best), ((b_name, _), b_best)| {
      a_best.cmp(b_best).then_with(|| a_name.cmp(b_name))
    });
    for ((export_name, _), (_, module_idx)) in conflicts {
      let Module::Normal(module) = &self.module_table[module_idx] else {
        continue;
      };
      let resolved_export = &self.metas[module_idx].resolved_exports[&export_name];
      let exporters = std::iter::once(resolved_export.symbol_ref)
        .chain(
          resolved_export
            .potentially_ambiguous_symbol_refs
            .iter()
            .flat_map(|refs| refs.iter().copied()),
        )
        .filter_map(|symbol_ref| {
          let owner = self.module_table[symbol_ref.owner].as_normal()?;
          let named_export = owner.named_exports.get(&export_name)?;
          Some(NamespaceConflictExporter {
            source: owner.source.clone(),
            module_id: owner.id.to_string(),
            stable_id: owner.stable_id.to_string(),
            span_of_identifier: named_export.span,
          })
        })
        .collect::<Vec<_>>();
      if exporters.len() < 2 {
        continue;
      }
      self.diagnostics.push(
        BuildDiagnostic::namespace_conflict(
          export_name.to_string(),
          module.id.to_string(),
          module.stable_id.to_string(),
          exporters,
        )
        .with_severity_warning(),
      );
    }
  }

  /// Update the metadata of CommonJS modules.
  /// - Safe to eliminate interop default export
  ///   e.g.
  /// ```js
  /// // index.js
  /// import a from './a'
  /// a.something // this property could safely rewrite to `a.something` rather than `a.default.something`
  ///
  /// // a.js
  /// module.exports = require('./mod.js')
  ///
  /// // mod.js
  /// exports.something = 1
  /// ```
  fn update_cjs_module_meta(&mut self) -> Option<IndexBitSet<ModuleIdx>> {
    let relation_with_commonjs_map = self
      .module_table
      .modules
      .iter()
      .filter_map(|module| {
        let module = module.as_normal()?;
        if module.exports_kind.is_commonjs() {
          Some((module.idx, RelationWithCommonjs::Commonjs))
        } else if self.metas[module.idx].has_dynamic_exports {
          Some((module.idx, RelationWithCommonjs::IndirectDependOnCommonjs))
        } else {
          None
        }
      })
      .collect::<FxHashMap<ModuleIdx, RelationWithCommonjs>>();

    let idx_to_symbol_ref_to_module_idx_map = self
      .module_table
      .par_iter_enumerated()
      .filter_map(|(idx, module)| {
        // a cjs module could only be referenced by normal modules.
        let module = module.as_normal()?;
        let mut named_import_to_cjs_module = FxHashMap::default();
        let mut import_record_ns_to_cjs_module = FxHashMap::default();
        module.named_imports.iter().for_each(|(_, named_import)| {
          let rec = &module.import_records[named_import.record_idx];
          if let Some(module_idx) = rec.resolved_module && relation_with_commonjs_map.contains_key(&module_idx) {
            named_import_to_cjs_module.insert(named_import.imported_as, module_idx);
          }
        });
        module.import_records.iter().for_each(|item| {
          if let Some(module_idx) = item.resolved_module && let Some(RelationWithCommonjs::Commonjs) = relation_with_commonjs_map.get(&module_idx) {
            import_record_ns_to_cjs_module.insert(item.namespace_ref, module_idx);
          }
        });
        (!named_import_to_cjs_module.is_empty() || !import_record_ns_to_cjs_module.is_empty()).then_some((idx, (named_import_to_cjs_module, import_record_ns_to_cjs_module)))
      })
      .collect::<FxHashMap<ModuleIdx, (FxHashMap<SymbolRef, ModuleIdx>, FxHashMap<SymbolRef, ModuleIdx>)>>();
    // Preserved files expose the exports object to consumers outside the graph. HMR
    // can replace the function without rebuilding its callers.
    let exposed = (!self.options.preserve_modules
      && !self.options.is_dev_mode_enabled()
      && !idx_to_symbol_ref_to_module_idx_map.is_empty())
    .then(|| self.exposed_cjs_exports(idx_to_symbol_ref_to_module_idx_map.keys().copied()));
    for (k, (named_import_to_cjs_module, import_record_ns_to_cjs_module)) in
      idx_to_symbol_ref_to_module_idx_map
    {
      let meta = &mut self.metas[k];
      meta.named_import_to_cjs_module = named_import_to_cjs_module;
      meta.import_record_ns_to_cjs_module = import_record_ns_to_cjs_module;
    }
    exposed
  }

  /// Check once per binding, even if a JSX transform emits thousands of calls to it.
  /// See internal-docs/linking/commonjs-import-calls/implementation.md.
  fn mark_cjs_functions_never_reading_this(
    &mut self,
    importer: ModuleIdx,
    exposed: &IndexBitSet<ModuleIdx>,
  ) {
    let meta = &self.metas[importer];
    for (&binding, &target) in &meta.named_import_to_cjs_module {
      let Some(alias) = &self.symbols.get(binding).namespace_alias else { continue };
      if meta.import_record_ns_to_cjs_module.get(&alias.namespace_ref) != Some(&target) {
        continue;
      }
      if let Some(module) = self.module_table[target].as_normal()
        && is_audited_react_cjs_export(module, alias.property_name.as_str()).unwrap_or(false)
      {
        binding.flags_mut(&mut self.symbols).insert(SymbolRefFlags::CjsFunctionNeverReadsThis);
        continue;
      }
      if let Some(export) = self.metas[target].resolved_exports.get(&alias.property_name)
        && export.came_from_commonjs
        && export.cjs_conflicting_symbol_refs.is_none()
        && !exposed.has_bit(export.symbol_ref.owner)
        && export
          .symbol_ref
          .flags(&self.symbols)
          .is_some_and(|flags| flags.contains(SymbolRefFlags::CjsFunctionNeverReadsThis))
      {
        binding.flags_mut(&mut self.symbols).insert(SymbolRefFlags::CjsFunctionNeverReadsThis);
      }
    }
  }

  /// Return the end of the chain so receiver exposure can continue through an ESM barrel.
  fn expose_cjs_reexport_chain(
    &self,
    exposed: &mut IndexBitSet<ModuleIdx>,
    mut idx: ModuleIdx,
  ) -> Option<ModuleIdx> {
    loop {
      if !exposed.set_bit(idx) {
        return None;
      }
      let Some(module) = self.module_table[idx].as_normal() else { break };
      let Some(target) = direct_cjs_reexport_target(module) else { break };
      idx = target;
    }
    Some(idx)
  }

  /// Whether a non-Node default lookup (`lib.x` or `ns.default.x`) on `target`
  /// must stay at runtime because `target`, or a CommonJS re-export it forwards
  /// to, can yield a different default than `module.exports`.
  fn has_conditional_cjs_default(
    &self,
    target: ModuleIdx,
    cache: Option<&CjsReexportInteropCache>,
  ) -> bool {
    let Some(module) = self.module_table[target].as_normal() else {
      return false;
    };
    if !module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
      return module.ast_usage.contains(EcmaModuleAstUsage::ConditionalCjsDefault);
    }
    let Some(leaf) = resolve_direct_cjs_reexport_target_cached(&self.module_table, target, cache)
    else {
      return false;
    };
    if leaf.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
      self.has_conditional_cjs_default_non_direct(leaf.idx, cache)
    } else if leaf.exports_kind.is_commonjs() {
      leaf.ast_usage.contains(EcmaModuleAstUsage::ConditionalCjsDefault)
    } else {
      // `module.exports = require('./esm.js')` wraps the ESM namespace with
      // `__toCommonJS`, which sets `__esModule: true` (or returns `mod['module.exports']`).
      leaf.named_exports.contains_key("default")
        || self.metas[leaf.idx].resolved_exports.contains_key("module.exports")
    }
  }

  /// Walk all reachable re-export targets from a non-direct `IsCjsReexport` module
  /// (e.g. conditional or augmented `module.exports = require(...)`):
  /// `__toESM` unwraps `.default` only when the resulting object can have both
  /// a truthy `__esModule` marker and an own `default` property.
  fn has_conditional_cjs_default_non_direct(
    &self,
    root: ModuleIdx,
    cache: Option<&CjsReexportInteropCache>,
  ) -> bool {
    if let Some(cache) = cache {
      match cache.non_direct_conditional_defaults[root.index()].load(Ordering::Relaxed) {
        COND_FALSE => return false,
        COND_TRUE => return true,
        _ => {}
      }
    }
    let Some(start) =
      cache.map_or(Some(root), |c| c.resolve_neutral_target(&self.module_table, root))
    else {
      if let Some(cache) = cache {
        cache.non_direct_conditional_defaults[root.index()].store(COND_FALSE, Ordering::Relaxed);
      }
      return false;
    };
    if start != root
      && let Some(cache) = cache
    {
      match cache.non_direct_conditional_defaults[start.index()].load(Ordering::Relaxed) {
        COND_FALSE => {
          cache.non_direct_conditional_defaults[root.index()].store(COND_FALSE, Ordering::Relaxed);
          return false;
        }
        COND_TRUE => {
          cache.non_direct_conditional_defaults[root.index()].store(COND_TRUE, Ordering::Relaxed);
          return true;
        }
        _ => {}
      }
    }
    let result = self.eval_conditional_cjs_default_non_direct(start, cache);
    if let Some(cache) = cache {
      let encoded = if result { COND_TRUE } else { COND_FALSE };
      cache.non_direct_conditional_defaults[start.index()].store(encoded, Ordering::Relaxed);
      if start != root {
        cache.non_direct_conditional_defaults[root.index()].store(encoded, Ordering::Relaxed);
      }
    }
    result
  }

  fn eval_conditional_cjs_default_non_direct(
    &self,
    start: ModuleIdx,
    cache: Option<&CjsReexportInteropCache>,
  ) -> bool {
    const VISITED_OVERRIDDEN: u8 = 1;
    const VISITED_UNOVERRIDDEN: u8 = 2;

    let mut may_have_es_module = false;
    let mut may_have_default = false;
    let mut self_aliased_props: Option<FxHashSet<&str>> = None;
    let mut escaping_prop_reads: Option<FxHashSet<&str>> = None;
    let mut visited: FxHashMap<ModuleIdx, u8> = FxHashMap::default();
    let mut stack = smallvec::SmallVec::<[(ModuleIdx, bool); 4]>::from_slice(&[(start, false)]);
    while let Some((idx, default_overridden)) = stack.pop() {
      let state = visited.entry(idx).or_insert(0);
      if (*state & VISITED_UNOVERRIDDEN) != 0
        || (default_overridden && (*state & VISITED_OVERRIDDEN) != 0)
      {
        continue;
      }
      *state |= if default_overridden { VISITED_OVERRIDDEN } else { VISITED_UNOVERRIDDEN };
      let Some(module) = self.module_table[idx].as_normal() else {
        // An external target's `__esModule` / `default` is unknown at link time.
        return true;
      };
      if module.exports_kind.is_commonjs() {
        let can_override = cache.is_some_and(|c| c.can_override_writable_default(idx));
        let ignore_writable_default = default_overridden
          && can_override
          && module.ast_usage.contains(EcmaModuleAstUsage::CjsWritableDefault);
        if !ignore_writable_default
          && module.ast_usage.intersects(
            EcmaModuleAstUsage::SeparateCjsDefault | EcmaModuleAstUsage::ConditionalCjsDefault,
          )
        {
          return true;
        }
        // Stock React CJS development builds inspect `module[...]` inside `enqueueTask`,
        // setting opaque interop flags even though they never set `__esModule` or `default`.
        // Honor any explicit interop evidence or re-export edges first so patched entries
        // and targets still keep the runtime lookup.
        let ignore_opaque_react_dev_module_ref = is_audited_react_cjs_dev_build(module)
          && !module.named_exports.is_empty()
          && !module
            .ast_usage
            .intersects(EcmaModuleAstUsage::EsModuleFlag | EcmaModuleAstUsage::IsCjsReexport)
          && !module.named_exports.contains_key("default")
          && !module.named_exports.contains_key("__esModule")
          && module.ecma_view.cjs_prop_alias_usage.is_none();
        if !ignore_opaque_react_dev_module_ref {
          may_have_es_module |= module
            .ast_usage
            .intersects(EcmaModuleAstUsage::EsModuleFlag | EcmaModuleAstUsage::MayHaveCjsEsModule);
          if !ignore_writable_default {
            may_have_default |= module.ast_usage.contains(EcmaModuleAstUsage::MayHaveCjsDefault);
          }
        }
        if let Some(usage) = module.ecma_view.cjs_prop_alias_usage.as_deref() {
          if !usage.self_aliased_props.is_empty() {
            if escaping_prop_reads.as_ref().is_some_and(|reads| {
              usage.self_aliased_props.iter().any(|prop| reads.contains(prop.as_str()))
            }) {
              return true;
            }
            self_aliased_props
              .get_or_insert_default()
              .extend(usage.self_aliased_props.iter().map(CompactStr::as_str));
          }
          if !usage.escaping_prop_reads.is_empty() {
            if self_aliased_props.as_ref().is_some_and(|aliases| {
              usage.escaping_prop_reads.iter().any(|prop| aliases.contains(prop.as_str()))
            }) {
              return true;
            }
            escaping_prop_reads
              .get_or_insert_default()
              .extend(usage.escaping_prop_reads.iter().map(CompactStr::as_str));
          }
        }
        if module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
          let child_overridden = default_overridden
            || (can_override
              && module.ast_usage.contains(EcmaModuleAstUsage::CjsDefaultOverwrittenWithSelf)
              && self.reachable_since[idx] == u32::MAX);
          for &rec_idx in &module.cjs_reexport_import_record_ids {
            if let Some(dep_idx) = module.import_records[rec_idx].resolved_module
              && let Some(next_idx) = cache
                .map_or(Some(dep_idx), |c| c.resolve_neutral_target(&self.module_table, dep_idx))
            {
              stack.push((next_idx, child_overridden));
            }
          }
        }
      } else {
        if module.named_exports.contains_key("default")
          || self.metas[idx].resolved_exports.contains_key("module.exports")
        {
          return true;
        }
        // `__toCommonJS` still sets `__esModule: true` on the returned object.
        may_have_es_module = true;
      }
      if may_have_es_module && may_have_default {
        return true;
      }
    }
    false
  }

  /// A named read through `export *` is still unbound. Propagate exposure
  /// through the barrel only if its namespace can be a receiver.
  fn expose_cjs_receiver(&self, exposed: &mut IndexBitSet<ModuleIdx>, idx: ModuleIdx) {
    let mut pending = smallvec::SmallVec::<[ModuleIdx; 4]>::from_slice(&[idx]);
    while let Some(idx) = pending.pop() {
      if let Some(idx) = self.expose_cjs_reexport_chain(exposed, idx)
        && let Some(module) = self.module_table[idx].as_normal()
        && module.has_star_export()
      {
        pending.extend(module.star_export_module_ids());
      }
    }
  }

  /// Named imports only read properties. Other consumers can replace a function on the
  /// exports object, even through an alias of a module that forwards the same object.
  fn exposed_cjs_exports(
    &self,
    importers: impl Iterator<Item = ModuleIdx>,
  ) -> IndexBitSet<ModuleIdx> {
    let mut exposed = IndexBitSet::new(self.module_table.modules.len());
    for &idx in self.entries.keys() {
      self.expose_cjs_receiver(&mut exposed, idx);
    }
    for idx in importers {
      let Some(module) = self.module_table[idx].as_normal() else { continue };
      if module.ast_usage.contains(EcmaModuleAstUsage::DirectCjsReexport) {
        continue;
      }
      for record in &module.import_records {
        if record.kind != ImportKind::Import
          && let Some(target) = record.resolved_module
        {
          self.expose_cjs_receiver(&mut exposed, target);
        }
      }
      for import in module.named_imports.values() {
        if specifier_needs_interop(&import.imported)
          && let Some(target) = module.import_records[import.record_idx].resolved_module
        {
          self.expose_cjs_receiver(&mut exposed, target);
        }
      }
    }
    exposed
  }

  fn add_exports_for_export_star(
    normal_modules: &IndexModules,
    resolve_exports: &mut FxHashMap<CompactStr, ResolvedExport>,
    mut star_export_record_by_name: Option<&mut FxHashMap<CompactStr, ImportRecordIdx>>,
    root: ModuleIdx,
    shimmed_exports: Option<&LinkingMetadataVec>,
  ) {
    enum Step {
      Enter(ModuleIdx, Option<ImportRecordIdx>),
      AddExportsOf(ModuleIdx, Option<ImportRecordIdx>),
      Leave,
    }
    // Depth first with an explicit stack, since a long `export *` chain overflows the call stack.
    let mut module_stack = vec![];
    let mut steps = vec![Step::Enter(root, None)];
    while let Some(step) = steps.pop() {
      let (dep_id, root_record) = match step {
        Step::Enter(module_idx, root_record) => {
          if module_stack.contains(&module_idx) {
            continue;
          }
          let Module::Normal(module) = &normal_modules[module_idx] else {
            continue;
          };
          module_stack.push(module_idx);
          steps.push(Step::Leave);
          // Only the root module's own records go into its map. A CommonJS re-export edge has no
          // `export *` record, so names reached through it get none, not a deeper module's record.
          let is_root = module_stack.len() == 1;
          let cjs_reexports = module
            .ast_usage
            .contains(EcmaModuleAstUsage::IsCjsReexport)
            .then_some(&module.ecma_view.cjs_reexport_import_record_ids)
            .into_iter()
            .flatten()
            .filter_map(|&rec_idx| module.import_records[rec_idx].resolved_module);
          let start = steps.len();
          steps.extend(
            module
              .star_export_records()
              .map(|(rec_idx, dep_id)| (Some(rec_idx), dep_id))
              .chain(cjs_reexports.map(|dep_id| (None, dep_id)))
              .map(|(rec_idx, dep_id)| {
                Step::AddExportsOf(dep_id, if is_root { rec_idx } else { root_record })
              }),
          );
          // Reversed so they are taken in source order.
          steps[start..].reverse();
          continue;
        }
        Step::AddExportsOf(dep_id, root_record) => (dep_id, root_record),
        Step::Leave => {
          module_stack.pop();
          continue;
        }
      };
      let Module::Normal(dep_module) = &normal_modules[dep_id] else {
        continue;
      };
      // if matches!(dep_module.exports_kind, ExportsKind::CommonJs) {
      //   continue;
      // }

      let exports = dep_module
        .named_exports
        .iter()
        .filter(|_| shimmed_exports.is_none())
        .map(|(name, export)| (name, export.referenced, export.came_from_commonjs))
        .chain(shimmed_exports.into_iter().flat_map(|metas| {
          metas[dep_id].shimmed_missing_exports.iter().map(|(name, &symbol)| (name, symbol, false))
        }));
      for (exported_name, referenced, came_from_commonjs) in exports {
        // ES6 export star statements ignore exports named "default"
        if exported_name.as_str() == "default" && !came_from_commonjs {
          continue;
        }
        // This export star is shadowed if any file in the stack has a matching real named export
        if module_stack.iter().any(|id| {
          normal_modules[*id].as_normal().is_some_and(|module| {
            module.named_exports.contains_key(exported_name)
              || shimmed_exports
                .is_some_and(|metas| metas[*id].shimmed_missing_exports.contains_key(exported_name))
          })
        }) {
          continue;
        }
        // We have filled `resolve_exports` with `named_exports`. If the export is already exists, it means that the importer
        // has a named export with the same name. So the export from dep module is shadowed.
        if let Some(resolved_export) = resolve_exports.get_mut(exported_name) {
          // Shims are fallbacks: they cannot invalidate a real export or its ambiguity.
          // See internal-docs/code-splitting/implementation.md.
          if shimmed_exports.is_some() {
            continue;
          }
          if referenced != resolved_export.symbol_ref {
            if resolved_export.came_from_commonjs || came_from_commonjs {
              // CJS conflict: at least one side came from CJS (e.g., conditional re-exports
              // mixing ESM and CJS targets). Track these separately — they're expected runtime
              // branches, not static ambiguity errors.
              resolved_export
                .cjs_conflicting_symbol_refs
                .get_or_insert(Box::default())
                .push(referenced);
            } else {
              resolved_export
                .potentially_ambiguous_symbol_refs
                .get_or_insert(Box::default())
                .push(referenced);
            }
          }
        } else {
          resolve_exports
            .insert(exported_name.clone(), ResolvedExport::new(referenced, came_from_commonjs));
          if let Some(root_record) = root_record
            && let Some(map) = star_export_record_by_name.as_deref_mut()
          {
            map.insert(exported_name.clone(), root_record);
          }
        }
      }

      steps.push(Step::Enter(dep_id, root_record));
    }
  }

  fn register_shimmed_exports(&mut self) {
    let mut has_shims = false;
    for meta in &mut self.metas {
      has_shims |= !meta.shimmed_missing_exports.is_empty();
      meta.resolved_exports.extend(
        meta
          .shimmed_missing_exports
          .iter()
          .map(|(name, &symbol)| (name.clone(), ResolvedExport::new(symbol, false))),
      );
    }
    if !has_shims {
      return;
    }
    let exports = self
      .module_table
      .modules
      .par_iter()
      .filter_map(|module| {
        let module = module.as_normal()?;
        if !module.has_star_export() {
          return None;
        }
        let meta = &self.metas[module.idx];
        let mut exports = meta.resolved_exports.clone();
        let mut records = meta.star_export_record_by_name.clone();
        // Namespace requests can add earlier candidates, so select star shims afresh.
        exports.retain(|name, export| {
          let symbol = export.symbol_ref;
          let is_propagated_shim = symbol.owner != module.idx
            && self.metas[symbol.owner].shimmed_missing_exports.get(name) == Some(&symbol);
          if is_propagated_shim {
            records.remove(name);
          }
          !is_propagated_shim
        });
        Self::add_exports_for_export_star(
          &self.module_table.modules,
          &mut exports,
          self.options.is_strict_execution_order_enabled().then_some(&mut records),
          module.idx,
          Some(&self.metas),
        );
        Some((module.idx, exports, records))
      })
      .collect::<Vec<_>>();
    for (idx, exports, records) in exports {
      self.metas[idx].resolved_exports = exports;
      self.metas[idx].star_export_record_by_name = records;
    }
  }

  fn shim_missing_namespace_exports(&mut self) {
    let mut requested = FxIndexSet::default();
    for stmt_infos in &self.stmt_infos {
      for stmt in stmt_infos.iter() {
        for reference in &stmt.referenced_symbols {
          let SymbolOrMemberExprRef::MemberExpr(member) = reference else { continue };
          let mut symbol = self.symbols.canonical_ref_for(member.object_ref);
          for (cursor, prop) in member.prop_and_span_list.iter().enumerate() {
            if cursor + 1 == member.prop_and_span_list.len() && member.write_target.is_some() {
              break;
            }
            let Some(module) = self.module_table[symbol.owner].as_normal() else { break };
            if module.namespace_object_ref != symbol {
              break;
            }
            let meta = &self.metas[module.idx];
            let Some(export) = meta.resolved_exports.get(&prop.name) else {
              if !meta.has_dynamic_exports {
                requested.insert((module.idx, prop.name.clone()));
              }
              break;
            };
            if export.came_from_commonjs
              || export.potentially_ambiguous_symbol_refs.as_ref().is_some_and(|others| {
                others.iter().any(|&other| {
                  ResolvedBinding::of(&self.module_table.modules, &self.symbols, other)
                    != ResolvedBinding::of(
                      &self.module_table.modules,
                      &self.symbols,
                      export.symbol_ref,
                    )
                })
              })
            {
              break;
            }
            symbol = self.symbols.canonical_ref_for(export.symbol_ref);
          }
        }
      }
    }
    if requested.is_empty() {
      return;
    }
    for (idx, name) in requested {
      shim_missing_export(
        self.module_table[idx].as_normal().unwrap(),
        &name,
        &mut self.metas[idx],
        &mut self.symbols,
        &mut self.diagnostics,
        self.options.checks.contains(EventKindSwitcher::ShimmedExport),
      );
    }
    self.register_shimmed_exports();
  }

  /// Strict-execution-order only: record the star re-export paths behind every non-ambiguous
  /// export of a statically namespace-imported (`import * as ns`) or used-`require()` module,
  /// keyed by the importee's namespace object. Dynamic imports are deliberately NOT scanned here:
  /// `import()` consumption flows through the entry export interface, and
  /// `create_exports_for_ecma_modules` already records those paths per referenced entry export
  /// (keyed by the export's symbol, gated by the entry-chunk arm of `collect_frozen_reexport_usage`),
  /// including when code splitting is disabled.
  ///
  /// A namespace object consumed as a whole retains EVERY export — including bindings reached
  /// through `export *` chains that no named import or statically resolved member read records.
  /// Without a recorded path, an init-owning barrel on such a chain has no retained-re-export
  /// evidence for its excluded star hop, so its `init_*` never initializes a side-effect-free
  /// definer that only the namespace observes. `collect_frozen_reexport_usage` gates every
  /// namespace-keyed path on the namespace object actually being included, so a namespace
  /// tree-shaking drops retains nothing here.
  fn record_namespace_consumed_star_reexport_paths(&mut self) {
    if !self.options.is_strict_execution_order_enabled() {
      return;
    }
    let mut namespace_consumed = FxHashSet::default();
    for module in self.module_table.modules.iter().filter_map(|module| module.as_normal()) {
      for named_import in module.named_imports.values() {
        if matches!(named_import.imported, Specifier::Star)
          && let Some(importee_idx) = module.import_records[named_import.record_idx].resolved_module
        {
          namespace_consumed.insert(importee_idx);
        }
      }
      for rec in &module.import_records {
        if rec.kind == ImportKind::Require
          && !rec.meta.contains(ImportRecordMeta::IsRequireUnused)
          && let Some(importee_idx) = rec.resolved_module
        {
          namespace_consumed.insert(importee_idx);
        }
      }
    }
    for importee_idx in namespace_consumed {
      let Some(importee) = self.module_table[importee_idx].as_normal() else {
        continue;
      };
      // Key every path by the importee's namespace object, not by each export's canonical symbol:
      // an export used through a DIFFERENT route (a direct import elsewhere) must not retain a
      // barrel path nobody consumes. `collect_frozen_reexport_usage` gates a namespace-keyed path
      // on the namespace object actually being included — the exact breadth demand.
      let namespace_ref = importee.namespace_object_ref;
      let meta = &self.metas[importee_idx];
      for export_name in meta.sorted_and_non_ambiguous_resolved_exports.keys() {
        record_star_reexport_path(
          importee_idx,
          export_name,
          namespace_ref,
          &self.module_table.modules,
          &self.metas,
          &mut self.star_reexport_records_by_imported_symbol,
        );
      }
    }
  }

  /// Match a call or write on the exports object. A known object can still
  /// have an unknown property, for example when an importer added the method.
  fn cjs_receiver_target(
    &self,
    props: &[MemberExprProp],
    module: Option<ModuleIdx>,
    is_default_import: bool,
    resolved: Option<(SymbolRef, bool, usize)>,
  ) -> Option<(ModuleIdx, Option<SymbolRef>)> {
    if let Some((target, _, offset)) = resolved {
      return (props.len() == offset + 1).then_some((module?, Some(target)));
    }
    let prop = match props {
      [prop] => prop,
      // `ns.default.parse()` can call on the exports object. In
      // `lib.default.parse()` the default import already refers to the object.
      [first, prop] if !is_default_import && first.name == "default" => prop,
      _ => return None,
    };
    let idx = module?;
    let target = self.metas[idx]
      .resolved_exports
      .get(&prop.name)
      .filter(|export| export.came_from_commonjs)
      .map(|export| export.symbol_ref);
    Some((idx, target))
  }

  /// Resolve identifier replacements after ESM imports and re-exports have been bound.
  fn may_replace_cjs_method(&self, member: &MemberExprRef, stmts: &StmtInfos) -> bool {
    if member.ignores_receiver {
      return false;
    }
    let Some(&rhs) =
      stmts.cjs_receiver_refs.as_ref().and_then(|refs| refs.replacements.get(&member.node_id))
    else {
      return true;
    };
    !self
      .symbols
      .canonical_ref_for(rhs)
      .flags(&self.symbols)
      .is_some_and(|flags| flags.contains(SymbolRefFlags::NeverReadsThis))
  }

  /// Try to find the final pointed `SymbolRef` of the member expression.
  /// ```js
  /// // index.js
  /// import * as foo_ns from './foo';
  /// foo_ns.bar_ns.c;
  /// // foo.js
  /// export * as bar_ns from './bar';
  /// // bar.js
  /// export const c = 1;
  /// ```
  /// The final pointed `SymbolRef` of `foo_ns.bar_ns.c` is the `c` in `bar.js`.
  #[expect(clippy::too_many_lines)]
  fn resolve_member_expr_refs(
    &mut self,
    side_effects_modules: &FxHashSet<ModuleIdx>,
    normal_symbol_exports_chain_map: &FxHashMap<SymbolRef, Vec<SymbolRef>>,
    mut exposed: Option<IndexBitSet<ModuleIdx>>,
  ) {
    let diagnostics = append_only_vec::AppendOnlyVec::new();
    let unknown_receivers = append_only_vec::AppendOnlyVec::new();
    let called_exports = append_only_vec::AppendOnlyVec::new();
    let replacements = append_only_vec::AppendOnlyVec::new();
    let unresolved_replacements = append_only_vec::AppendOnlyVec::new();
    let reexported_receivers = append_only_vec::AppendOnlyVec::new();
    // A JSON default object whose `data.key` accesses get rewritten to the statically split
    // per-key exports must stay un-split once it is mutated or escapes (see
    // `collect_non_splittable_json_defaults`). Such a mutation/escape in one module invalidates
    // the optimization for reads of the same JSON default in *any* module (e.g. when the default
    // is mutated through a re-exporting wrapper), so the non-splittable set must be unioned across
    // the whole graph before any read is resolved below. Only pay for the scan when JSON exists.
    let has_json_module = self.module_table.modules.iter().any(|module| {
      module.as_normal().is_some_and(|module| matches!(module.module_type, ModuleType::Json))
    });
    let non_splittable_json_defaults: FxHashSet<SymbolRef> = if has_json_module {
      self
        .module_table
        .modules
        .par_iter()
        .zip(self.stmt_infos.par_iter())
        .map(|(module, stmt_infos)| match module {
          Module::Normal(_) => self.collect_non_splittable_json_defaults(stmt_infos),
          Module::External(_) => FxHashSet::default(),
        })
        .collect::<Vec<_>>()
        .into_iter()
        .flatten()
        .collect()
    } else {
      FxHashSet::default()
    };
    let strict_execution_order = self.options.is_strict_execution_order_enabled();
    // Same modes as the React rule for named imports in `update_cjs_module_meta`.
    let allows_react_member_calls =
      !self.options.preserve_modules && !self.options.is_dev_mode_enabled();
    let mut has_cjs_reexport = false;
    let mut has_self_default_overwrite = false;
    for module in self.module_table.modules.iter().filter_map(|module| module.as_normal()) {
      if module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
        has_cjs_reexport = true;
        if module.ast_usage.contains(EcmaModuleAstUsage::CjsDefaultOverwrittenWithSelf) {
          has_self_default_overwrite = true;
          break;
        }
      }
    }
    let cjs_reexport_cache = has_cjs_reexport.then(|| {
      let externally_mutable = (has_self_default_overwrite && allows_react_member_calls)
        .then(|| self.collect_externally_mutable_cjs_exports());
      CjsReexportInteropCache::new(self.module_table.modules.len(), externally_mutable)
    });
    let cjs_reexport_cache = cjs_reexport_cache.as_ref();
    let mut resolved_meta_data = self
      .module_table
      .modules
      .par_iter()
      .zip(self.stmt_infos.par_iter())
      .map(|(module, stmt_infos)| match module {
        Module::Normal(module) => {
          let mut resolved_map = FxHashMap::default();
          let mut folded_namespace_in_checks = FxHashMap::default();
          let mut side_effects_dependency = vec![];
          let mut written_cjs_exports: Vec<SymbolRef> = vec![];
          let mut star_reexport_consumptions: Vec<MemberReadConsumption> = vec![];
          let mut deferred_access_targets = FxHashMap::default();
          let mut deferred_namespace_writes = FxHashMap::default();
          let deferred_cjs_namespace_imports =
            &self.metas[module.idx].deferred_cjs_namespace_imports;
          let import_defer = self.options.experimental.is_import_defer_enabled();
          let enforce_deferred_namespace_writes = import_defer
            && !self.options.format.is_esm()
            && !matches!(self.options.strict, StrictMode::Always);
          let is_deferred_namespace_canonical = |sym: SymbolRef| {
            let meta = &self.metas[sym.owner];
            meta.deferred_namespace_ref == Some(sym)
              || meta.deferred_cjs_namespaces.values().any(|ns| ns.symbol_ref == sym)
          };
          if enforce_deferred_namespace_writes
            && let Some(writes) = module.ecma_view.deferred_computed_member_writes.as_deref()
          {
            for &(object_ref, member_node_id, write_kind) in &writes.direct {
              if deferred_cjs_namespace_imports.contains_key(&object_ref)
                || is_deferred_namespace_canonical(self.symbols.canonical_ref_for(object_ref))
              {
                deferred_namespace_writes.insert(member_node_id, write_kind);
              }
            }
          }
          // See internal-docs/import-defer/implementation.md.
          let mut record_deferred_write =
            |member_expr_ref: &MemberExprRef, prop_idx: usize, forwarded: Option<SymbolRef>| {
              if !enforce_deferred_namespace_writes
                || !forwarded.is_none_or(&is_deferred_namespace_canonical)
              {
                return;
              }
              if prop_idx + 1 == member_expr_ref.prop_and_span_list.len()
                && let Some(write_kind) = member_expr_ref.write_target
              {
                deferred_namespace_writes.insert(member_expr_ref.node_id, write_kind);
              } else if forwarded.is_some()
                && prop_idx == member_expr_ref.prop_and_span_list.len()
                && let Some(writes) = module.ecma_view.deferred_computed_member_writes.as_deref()
                && let Some(&(computed_node_id, write_kind)) =
                  writes.on_member_chain.get(&member_expr_ref.node_id)
              {
                deferred_namespace_writes.insert(computed_node_id, write_kind);
              }
            };
          stmt_infos.iter_enumerated().for_each(|(stmt_info_idx, stmt_info)| {
            stmt_info.referenced_symbols.iter().for_each(|symbol_ref| {
              // `depended_refs` is used to store necessary symbols that must be included once the resolved symbol gets included
              let mut depended_refs: Vec<SymbolRef> = vec![];
              // Strict-only: every (module, export) step this member chain statically resolves
              // through, recorded so re-export hops consumed via a namespace read retain their
              // barrel-forwarding evidence exactly like named imports do.
              let mut star_reexport_steps: Vec<(ModuleIdx, CompactStr)> = vec![];

              if let SymbolOrMemberExprRef::MemberExpr(member_expr_ref) = symbol_ref {
                let deferred_access = if !import_defer {
                  None
                } else if let Some(&rec_idx) =
                  deferred_cjs_namespace_imports.get(&member_expr_ref.object_ref)
                {
                  Some(DeferredAccess::Cjs(rec_idx))
                } else {
                  let canonical_ref = self.symbols.canonical_ref_for(member_expr_ref.object_ref);
                  let meta = &self.metas[canonical_ref.owner];
                  // An access through a re-export of a CommonJS deferred namespace object
                  // (`export { ns }`) keeps the object, whose traps evaluate the module. It
                  // cannot assign `import_x` of the other module.
                  if meta.deferred_cjs_namespaces.values().any(|ns| ns.symbol_ref == canonical_ref)
                  {
                    record_deferred_write(member_expr_ref, 0, None);
                    return;
                  }
                  (meta.deferred_namespace_ref == Some(canonical_ref))
                    .then_some(DeferredAccess::Esm(canonical_ref.owner))
                };
                // A local access to a CommonJS deferred namespace reads `import_x` directly, not
                // the deferred namespace object that `ns` links to.
                let cjs_namespace_ref = match deferred_access {
                  Some(DeferredAccess::Cjs(rec_idx)) => {
                    Some(module.import_records[rec_idx].namespace_ref)
                  }
                  _ => None,
                };
                if let Some(deferred_access) = deferred_access {
                  // A write (`ns.foo = v`, `ns.a.b++`, `delete ns.foo`) keeps the deferred
                  // namespace object, whose traps reject it. This holds for a CommonJS module
                  // too: a write target cannot hold the load of `import_x`, and a write to
                  // `import_x` skips the traps.
                  if member_expr_ref.is_write {
                    record_deferred_write(member_expr_ref, 0, None);
                    return;
                  }
                  // The key `then` of a deferred namespace is always absent, and reading it
                  // does not evaluate the module (spec `GetModuleNamespace`, defer phase).
                  let in_check_key =
                    module.ecma_view.namespace_in_checks.get(&member_expr_ref.node_id);
                  let key = member_expr_ref
                    .prop_and_span_list
                    .first()
                    .map(|prop| prop.name.as_str())
                    .or_else(|| in_check_key.map(CompactStr::as_str));
                  if key == Some("then") {
                    if in_check_key.is_some() {
                      folded_namespace_in_checks.insert(member_expr_ref.node_id, false);
                    }
                    resolved_map.insert(
                      member_expr_ref.node_id,
                      MemberExprRefResolution {
                        resolved: None,
                        prop_and_related_span_list: member_expr_ref.prop_and_span_list.clone(),
                        depended_refs: vec![],
                        target_commonjs_exported_symbol: None,
                        reference_id: member_expr_ref.reference_id,
                      },
                    );
                    return;
                  }
                  deferred_access_targets.insert(member_expr_ref.node_id, deferred_access);
                }
                if member_expr_ref.prop_and_span_list.is_empty() {
                  // `'key' in ns` with a known result reads nothing from `ns`. Without a
                  // resolution, the reference falls back to `ns` itself.
                  if let Some(key) =
                    module.ecma_view.namespace_in_checks.get(&member_expr_ref.node_id)
                    && let Some(value) =
                      self.try_fold_namespace_in_check(member_expr_ref.object_ref, key)
                  {
                    folded_namespace_in_checks.insert(member_expr_ref.node_id, value);
                    resolved_map.insert(
                      member_expr_ref.node_id,
                      MemberExprRefResolution {
                        resolved: None,
                        prop_and_related_span_list: vec![],
                        depended_refs: vec![],
                        target_commonjs_exported_symbol: None,
                        reference_id: member_expr_ref.reference_id,
                      },
                    );
                  } else if cjs_namespace_ref.is_some() {
                    resolved_map.insert(
                      member_expr_ref.node_id,
                      MemberExprRefResolution {
                        resolved: cjs_namespace_ref,
                        prop_and_related_span_list: vec![],
                        depended_refs: vec![],
                        target_commonjs_exported_symbol: None,
                        reference_id: member_expr_ref.reference_id,
                      },
                    );
                  }
                  return;
                }
                // First get the canonical ref of `foo_ns`, then we get the `NormalModule#namespace_object_ref` of `foo.js`.
                let object_canonical_ref = cjs_namespace_ref
                  .unwrap_or_else(|| self.symbols.canonical_ref_for(member_expr_ref.object_ref));
                let mut canonical_ref = object_canonical_ref;
                let mut canonical_ref_owner: &NormalModule =
                  match &self.module_table[canonical_ref.owner] {
                    Module::Normal(module) => module,
                    Module::External(_) => return,
                  };
                // Treat `import data from './x.json'; data.foo` as a namespace access so
                // it can be optimized to the underlying `foo` export. Skip this for writes
                // (`data.foo = ...`) since rewriting the write target to a bare identifier
                // (or worse, an inlined constant) is unsound and would crash the finalizer.
                // Also skip all reads from a JSON default object that is non-splittable, i.e. it
                // is mutated or escapes anywhere in the graph (`collect_non_splittable_json_defaults`),
                // because then the split `foo` export no longer reflects the live `data.foo`.
                // Finally, skip when the first prop is `"default"`: `data` is already the
                // default export value, and the JSON module's `"default"` named export points
                // to that same symbol, so the optimization would resolve `.default` to `data`
                // itself and silently drop the access. Since JSON resolution is single-level,
                // gating at setup is sufficient — the loop never re-enters for a JSON module
                // after the first iteration.
                let is_json_import_ns = matches!(canonical_ref_owner.module_type, ModuleType::Json)
                  && canonical_ref == canonical_ref_owner.default_export_ref
                  && member_expr_ref.object_ref_type == MemberExprObjectReferencedType::Default
                  && !member_expr_ref.is_write
                  && !non_splittable_json_defaults.contains(&canonical_ref)
                  && if canonical_ref_owner.is_default_only_json_module() {
                    // Splitting a default-only JSON property into a private binding requires a
                    // cross-chunk export when the JSON module is preserved or an entry (including
                    // dynamic entries), which would leak the private binding into its namespace.
                    !self.options.preserve_modules
                      && !self.entries.contains_key(&canonical_ref_owner.idx)
                      && self.metas[canonical_ref_owner.idx].json_property_symbols.is_some()
                  } else {
                    member_expr_ref
                      .prop_and_span_list
                      .first()
                      .is_none_or(|prop| prop.name.as_str() != "default")
                  };
                let mut is_namespace_ref = canonical_ref_owner.namespace_object_ref
                  == canonical_ref
                  || is_json_import_ns
                  || matches!(deferred_access, Some(DeferredAccess::Esm(_)));
                if strict_execution_order
                  && let Some(import) = module.named_imports.get(&member_expr_ref.object_ref)
                  && let Specifier::Literal(name) = &import.imported
                  && let Some(importee) = module.import_records[import.record_idx].resolved_module
                {
                  star_reexport_steps.push((importee, name.clone()));
                }
                let mut cursor = 0;
                while cursor < member_expr_ref.prop_and_span_list.len() && is_namespace_ref {
                  let prop = &member_expr_ref.prop_and_span_list[cursor];
                  let name = &prop.name;
                  let meta = &self.metas[canonical_ref_owner.idx];
                  // Stop before the written prop: the finalizer cannot write its bare binding into a
                  // member write target.
                  if let Some(error) = namespace_member_write_error(
                    module,
                    member_expr_ref,
                    cursor,
                    meta,
                    &self.symbols,
                  ) {
                    diagnostics.push(error);
                    break;
                  }
                  let (export_symbol_ref, from_json_property_map) = if is_json_import_ns
                    && let Some(json_props) = meta.json_property_symbols.as_deref()
                  {
                    (json_props.get(name).copied(), true)
                  } else {
                    (
                      meta.resolved_exports.get(name).and_then(|resolved_export| {
                        (!resolved_export.came_from_commonjs).then_some(resolved_export.symbol_ref)
                      }),
                      false,
                    )
                  };
                  let Some(export_symbol_ref) = export_symbol_ref else {
                    // when we try to resolve `a.b.c`, and found that `b` is not exported by module
                    // that `a` pointed to, convert the `a.b.c` into `void 0` if module `a` do not
                    // have any dynamic exports.
                    if !self.metas[canonical_ref_owner.idx].has_dynamic_exports {
                      resolved_map.insert(
                        member_expr_ref.node_id,
                        MemberExprRefResolution {
                          resolved: if is_json_import_ns { Some(canonical_ref) } else { None },
                          prop_and_related_span_list: member_expr_ref.prop_and_span_list[cursor..]
                            .to_vec(),
                          depended_refs: vec![],
                          target_commonjs_exported_symbol: None,
                          reference_id: member_expr_ref.reference_id,
                        },
                      );
                    }
                    if !self.metas[canonical_ref_owner.idx].has_dynamic_exports
                      && !is_json_import_ns
                    {
                      diagnostics.push(
                        BuildDiagnostic::import_is_undefined(
                          module.id.as_arc_str().clone(),
                          module.source.clone(),
                          member_expr_ref.span,
                          ArcStr::from(name.as_str()),
                          canonical_ref_owner.stable_id.to_string(),
                        )
                        .with_severity_warning(),
                      );
                    }
                    break;
                  };
                  if !from_json_property_map
                    && !meta.sorted_and_non_ambiguous_resolved_exports.contains_key(name)
                  {
                    resolved_map.insert(
                      member_expr_ref.node_id,
                      MemberExprRefResolution {
                        resolved: None,
                        prop_and_related_span_list: member_expr_ref.prop_and_span_list[cursor..]
                          .to_vec(),
                        depended_refs: vec![],
                        target_commonjs_exported_symbol: None,
                        reference_id: member_expr_ref.reference_id,
                      },
                    );
                    return;
                  }

                  if strict_execution_order && !from_json_property_map {
                    star_reexport_steps.push((canonical_ref_owner.idx, name.clone()));
                  }
                  depended_refs.push(export_symbol_ref);
                  if let Some(chains) = normal_symbol_exports_chain_map.get(&export_symbol_ref) {
                    depended_refs.extend(chains);
                    for item in chains {
                      if side_effects_modules.contains(&item.owner) {
                        side_effects_dependency.push(item.owner);
                      }
                    }
                  }
                  canonical_ref = self.symbols.canonical_ref_for(export_symbol_ref);
                  // If the canonical ref points to an external module, we can't resolve
                  // further properties statically. Break out of the loop and let the
                  // remaining properties be accessed at runtime.
                  let Some(normal_module) = self.module_table[canonical_ref.owner].as_normal()
                  else {
                    cursor += 1;
                    break;
                  };
                  canonical_ref_owner = normal_module;
                  cursor += 1;
                  is_namespace_ref = canonical_ref_owner.namespace_object_ref == canonical_ref;
                }
                if cursor > 0 {
                  // `barrel.get()` can become `import_lib.get()`. Follow the namespace
                  // alias to the original CommonJS import, even across several barrels.
                  if member_expr_ref.is_callee
                    && cursor == member_expr_ref.prop_and_span_list.len()
                    && let Some(alias) = &self.symbols.get(canonical_ref).namespace_alias
                    && let Some(&target) = self.metas[alias.namespace_ref.owner]
                      .import_record_ns_to_cjs_module
                      .get(&alias.namespace_ref)
                  {
                    reexported_receivers.push(target);
                  }
                  record_deferred_write(member_expr_ref, cursor, Some(canonical_ref));
                }
                let mut target_commonjs_exported_symbol = None;
                // Although the last one may not be a namespace ref, but it may reference a cjs
                // import record namespace, which may reference a export in commonjs module.
                // TODO: we could record if a module could potential reference a cjs symbol
                // so that we could skip this step.
                if cursor < member_expr_ref.prop_and_span_list.len() {
                  // An import bound to an ESM declaration reads that declaration, so look at the
                  // canonical symbol.
                  let maybe_namespace = depended_refs
                    .last()
                    .map_or(object_canonical_ref, |&symbol| self.symbols.canonical_ref_for(symbol));
                  let alias = self.symbols.get(maybe_namespace).namespace_alias.as_ref();
                  let ns = alias.map_or(maybe_namespace, |alias| alias.namespace_ref);
                  let is_cjs_default = self.metas[maybe_namespace.owner].preserved_cjs_default_ref
                    == Some(maybe_namespace);
                  let is_default_import = is_cjs_default || alias.is_some();
                  // Named imports and explicit default values have their own
                  // properties, even if the exports object uses the same names.
                  // A barrel can rename the default. Its import record still owns interop.
                  let default_module =
                    alias.filter(|alias| alias.property_name == "default").and_then(|_| {
                      self.metas[ns.owner].import_record_ns_to_cjs_module.get(&ns).copied()
                    });
                  let continue_resolve = alias.is_none_or(|alias| alias.property_name == "default")
                    && !default_module.is_some_and(|idx| {
                      has_separate_cjs_default_cached(
                        &self.module_table,
                        ns,
                        idx,
                        cjs_reexport_cache,
                      )
                    });
                  // corresponding to cases in:
                  // https://github.com/rolldown/rolldown/blob/30a5a2fc8fa6785821153922e21dc0273cc00c7a/crates/rolldown/tests/rolldown/tree_shaking/commonjs/main.js?plain=1#L3-L10
                  let cjs_module_idx = continue_resolve
                    .then(|| {
                      self.metas[maybe_namespace.owner]
                        .named_import_to_cjs_module
                        .get(&maybe_namespace)
                        .or_else(|| {
                          self.metas[maybe_namespace.owner]
                            .import_record_ns_to_cjs_module
                            .get(&maybe_namespace)
                        })
                        .or_else(|| {
                          // Only the namespace of a module with `export * from './x.cjs'` has
                          // its CommonJS exports, not the other bindings of that module.
                          (self.metas[maybe_namespace.owner].has_dynamic_exports
                            && self.module_table[maybe_namespace.owner]
                              .as_normal()
                              .is_some_and(|m| m.namespace_object_ref == maybe_namespace))
                          .then_some(&maybe_namespace.owner)
                        })
                        .copied()
                    })
                    .flatten()
                    .or_else(|| is_cjs_default.then_some(maybe_namespace.owner));
                  let prop = &member_expr_ref.prop_and_span_list[cursor].name;
                  let is_default = prop == "default";
                  // A re-export keeps the __toESM mode of the file that imported
                  // the CommonJS module, even if its reader uses the other mode.
                  let uses_default = is_default_import || is_default;
                  let is_node_esm = is_cjs_default
                    || (uses_default
                      && cjs_module_idx.is_some()
                      && self.module_table[ns.owner].as_normal().is_some_and(
                        NormalModule::should_consider_node_esm_spec_for_static_import,
                      ));
                  // Keep a conditional default at runtime. Still match calls
                  // and writes below in case it is the whole exports object.
                  let conditional_default = uses_default
                    && !is_node_esm
                    && cjs_module_idx
                      .is_some_and(|idx| self.has_conditional_cjs_default(idx, cjs_reexport_cache));
                  if let Some(cjs_idx) = cjs_module_idx
                    && !conditional_default
                    && let Some(m) = self.metas[cjs_idx].resolved_exports.get(prop)
                    && m.came_from_commonjs
                  {
                    // When the accessed property is `default`, check if `.default` represents
                    // the whole `module.exports` (rather than `exports.default`). This is true when:
                    // - Node ESM mode: __toESM always ignores __esModule flag
                    // - Non-node mode without __esModule: __toESM sets .default = module.exports
                    // In these cases, skip resolving `.default` to a specific CJS export.
                    let default_is_module_exports = is_default && {
                      let importee_has_es_module_flag = resolve_direct_cjs_reexport_target_cached(
                        &self.module_table,
                        cjs_idx,
                        cjs_reexport_cache,
                      )
                      .is_some_and(|importee| {
                        !importee.ecma_view.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport)
                          && importee.ecma_view.ast_usage.contains(EcmaModuleAstUsage::EsModuleFlag)
                      });
                      is_node_esm || !importee_has_es_module_flag
                    };

                    // `import_x.default.foo` can be read as `import_x.foo`, but `import_x` only has
                    // getters, so a write has to go through `import_x.default`. So does a call of
                    // `foo`, which gets the object it is read from as `this`, unless `foo` is an
                    // audited React export. See
                    // internal-docs/linking/commonjs-import-calls/implementation.md.
                    let is_written = member_expr_ref.write_target.is_some();
                    let call_needs_receiver = |export_idx: usize| {
                      member_expr_ref.is_callee
                        && export_idx + 1 == member_expr_ref.prop_and_span_list.len()
                        && !(allows_react_member_calls
                          && self.module_table[cjs_idx].as_normal().is_some_and(|cjs_module| {
                            is_audited_react_cjs_export(
                              cjs_module,
                              &member_expr_ref.prop_and_span_list[export_idx].name,
                            ) == Some(true)
                          }))
                    };

                    // A default-import alias starts the remaining member chain at the imported value.
                    if default_is_module_exports
                      && !is_default_import
                      && let Some(next_prop) = member_expr_ref.prop_and_span_list.get(cursor + 1)
                    {
                      if let Some(property) = self.metas[cjs_idx]
                        .resolved_exports
                        .get(&next_prop.name)
                        .and_then(|resolved_export| {
                          resolved_export.came_from_commonjs.then_some(resolved_export)
                        })
                      {
                        if next_prop.name == "default" {
                          // import * as ns; ns.default.default — can't optimize.
                          //
                          // __toESM sets import_ns.default = module.exports and __copyProps
                          // skips "default" (already set), so exports.default is only
                          // reachable via import_ns.default.default (two levels).
                          // If we advance cursor, props becomes ["default"] and the finalizer
                          // base is import_ns (#LOCAL_NAMESPACE has no namespace_alias to
                          // append .default), so the result is import_ns.default which is
                          // module.exports — not module.exports.default.
                          //
                          // Other non-"default" properties (e.g. ns.default.foo) work fine
                          // because __copyProps copies them onto the __toESM target, so
                          // import_ns.foo = module.exports.foo.
                        } else {
                          // If the access keeps `.default`, `default` stays in the remaining
                          // properties and the export follows it.
                          let keeps_default = is_written || call_needs_receiver(cursor + 1);
                          if !keeps_default {
                            cursor += 1;
                          }
                          target_commonjs_exported_symbol =
                            Some((property.symbol_ref, keeps_default, usize::from(keeps_default)));
                          depended_refs.push(property.symbol_ref);

                          if member_expr_ref.is_write {
                            written_cjs_exports.push(property.symbol_ref);
                          }
                        }
                      }
                    } else if default_is_module_exports || (is_default && is_default_import) {
                      // An unresolved CommonJS default access stays at runtime;
                      // include_statements keeps the CommonJS exports alive.
                      // For a default import (`lib.default`), `lib` already refers to
                      // `import_x.default`, so `.default` can never resolve to `exports.default`.
                      if default_is_module_exports
                        && member_expr_ref.is_write
                        && is_default_import
                        && let Some(next_prop) = member_expr_ref.prop_and_span_list.get(cursor + 1)
                        && let Some(property) = self.metas[cjs_idx]
                          .resolved_exports
                          .get(&next_prop.name)
                          .filter(|resolved_export| resolved_export.came_from_commonjs)
                      {
                        written_cjs_exports.push(property.symbol_ref);
                      }
                    } else {
                      target_commonjs_exported_symbol = Some((
                        m.symbol_ref,
                        is_default || is_written || call_needs_receiver(cursor),
                        0,
                      ));
                    }
                    depended_refs.push(m.symbol_ref);
                    // If this member expression is a write (e.g. `cjs.c = 'abcd'`), the
                    // CJS exported symbol should not be inlined as a constant since its
                    // value may change at runtime.
                    if member_expr_ref.is_write {
                      written_cjs_exports.push(m.symbol_ref);
                    }
                  }
                  // Calls and writes can come from different importers. Pair them
                  // by the symbol on the original exports object after resolution.
                  if continue_resolve
                    && (member_expr_ref.is_callee || member_expr_ref.write_target.is_some())
                    && let Some((idx, target)) = self.cjs_receiver_target(
                      &member_expr_ref.prop_and_span_list[cursor..],
                      default_module.or(cjs_module_idx),
                      is_default_import,
                      target_commonjs_exported_symbol,
                    )
                  {
                    if member_expr_ref.is_callee {
                      if let Some(target) = target {
                        called_exports.push(target);
                      } else {
                        unknown_receivers.push(idx);
                      }
                    } else {
                      if target_commonjs_exported_symbol.is_none()
                        && let Some(target) = target
                      {
                        written_cjs_exports.push(target);
                      }
                      // A Node importer can change what a later __toESM call returns.
                      // A CommonJS forwarder passes on the same object, so invalidate
                      // constants on the module that owns the resolved default.
                      if member_expr_ref
                        .prop_and_span_list
                        .last()
                        .is_some_and(|prop| matches!(prop.name.as_str(), "default" | "__esModule"))
                        && let Some(default) = self.metas[idx].resolved_exports.get("default")
                        && let Some(owner) = self.module_table[default.symbol_ref.owner].as_normal()
                        && owner.ast_usage.contains(EcmaModuleAstUsage::SeparateCjsDefault)
                      {
                        unknown_receivers.push(owner.idx);
                        target_commonjs_exported_symbol = None;
                      }
                      if self.may_replace_cjs_method(member_expr_ref, stmt_infos) {
                        if let Some(target) = target {
                          replacements.push((target, module.idx, member_expr_ref.node_id));
                        } else {
                          unresolved_replacements.push(idx);
                        }
                      }
                    }
                  }
                }

                if cursor > 0 || target_commonjs_exported_symbol.is_some() {
                  // The module namespace might be created in the other module get imported via named import instead of `import * as`.
                  // We need to include the possible export chain.
                  depended_refs.push(member_expr_ref.object_ref);
                  normal_symbol_exports_chain_map.get(&member_expr_ref.object_ref).inspect(
                    |refs| {
                      depended_refs.extend(*refs);
                    },
                  );
                }

                if cursor > 0 || target_commonjs_exported_symbol.is_some() {
                  // Record the consumed steps with the reading statement and the final canonical
                  // ref: `collect_frozen_reexport_usage` retains them only while that statement
                  // is included and the symbol is used (an inlined constant counts only when tree
                  // shaking keeps its declaring module).
                  if !star_reexport_steps.is_empty() {
                    star_reexport_consumptions.push((
                      stmt_info_idx,
                      canonical_ref,
                      star_reexport_steps,
                    ));
                  }
                  resolved_map.insert(
                    member_expr_ref.node_id,
                    MemberExprRefResolution {
                      resolved: Some(canonical_ref),
                      prop_and_related_span_list: member_expr_ref.prop_and_span_list[cursor..]
                        .to_vec(),
                      depended_refs,
                      target_commonjs_exported_symbol,
                      reference_id: member_expr_ref.reference_id,
                    },
                  );
                } else if cjs_namespace_ref.is_some() {
                  resolved_map.insert(
                    member_expr_ref.node_id,
                    MemberExprRefResolution {
                      resolved: cjs_namespace_ref,
                      prop_and_related_span_list: member_expr_ref.prop_and_span_list.clone(),
                      depended_refs,
                      target_commonjs_exported_symbol: None,
                      reference_id: member_expr_ref.reference_id,
                    },
                  );
                }
              }
            });
          });

          (
            resolved_map,
            folded_namespace_in_checks,
            side_effects_dependency,
            written_cjs_exports,
            star_reexport_consumptions,
            deferred_access_targets,
            deferred_namespace_writes,
          )
        }
        Module::External(_) => (
          FxHashMap::default(),
          FxHashMap::default(),
          vec![],
          vec![],
          vec![],
          FxHashMap::default(),
          FxHashMap::default(),
        ),
      })
      .collect::<Vec<_>>();

    debug_assert_eq!(self.metas.len(), resolved_meta_data.len());
    self.diagnostics.extend(diagnostics);
    if let Some(exposed) = &mut exposed {
      for idx in reexported_receivers {
        self.expose_cjs_receiver(exposed, idx);
      }
    }
    let mut receivers = unknown_receivers.into_iter().collect::<FxHashSet<_>>();
    let called = called_exports.into_iter().collect::<FxHashSet<_>>();
    let mut computed_calls = IndexBitSet::new(self.module_table.modules.len());
    let mut escaped = IndexBitSet::new(self.module_table.modules.len());
    for meta in &self.metas {
      for (symbol, &idx) in
        meta.named_import_to_cjs_module.iter().chain(&meta.import_record_ns_to_cjs_module)
      {
        let Some(flags) = symbol.flags(&self.symbols) else { continue };
        if self
          .symbols
          .get(*symbol)
          .namespace_alias
          .as_ref()
          .is_some_and(|alias| alias.property_name != "default")
        {
          continue;
        }
        if flags.contains(SymbolRefFlags::HasComputedMemberWrite) {
          receivers.insert(idx);
        }
        if flags.contains(SymbolRefFlags::HasComputedMemberCall) {
          self.expose_cjs_receiver(&mut computed_calls, idx);
        }
        if flags.contains(SymbolRefFlags::CjsObjectEscapes) {
          self.expose_cjs_receiver(&mut escaped, idx);
        }
      }
    }
    // `install(lib)` can supply a replacement to a static or computed call in
    // another importer. Conversely, `run(lib)` can call a known replacement.
    if !escaped.is_empty() {
      receivers
        .extend(called.iter().map(|symbol| symbol.owner).filter(|&idx| escaped.has_bit(idx)));
      receivers.extend(escaped.index_of_one().filter(|&idx| computed_calls.has_bit(idx)));
      computed_calls.union(&escaped);
    }
    // A new or multiply assigned property has no export symbol to match.
    // The write already keeps the namespace. A computed call on the same
    // object can invoke the replacement, even through a different forwarder.
    if unresolved_replacements.len() != 0 && !computed_calls.is_empty() {
      let mut written = IndexBitSet::new(self.module_table.modules.len());
      for idx in unresolved_replacements {
        self.expose_cjs_reexport_chain(&mut written, idx);
      }
      receivers.extend(written.index_of_one().filter(|&idx| computed_calls.has_bit(idx)));
    }
    // An assignment keeps the namespace only when it can supply a method
    // to a call, and only while the assignment itself survives tree shaking.
    for (target, importer, node) in replacements {
      if called.contains(&target)
        || computed_calls.has_bit(target.owner)
        || target.flags(&self.symbols).is_some_and(|f| f.contains(SymbolRefFlags::CjsCalledViaThis))
      {
        receivers.insert(target.owner);
        if let Some(resolution) = resolved_meta_data[importer.index()].0.get_mut(&node) {
          resolution.target_commonjs_exported_symbol = None;
        }
      }
    }
    for (idx, (_, _, _, writes, _, _, _)) in self.metas.indices().zip(&resolved_meta_data) {
      // A barrel call can replace a sibling before a named import calls it.
      // Decide whether to bind the receiver only after resolving those calls.
      if let Some(exposed) = &exposed
        && !self.metas[idx].named_import_to_cjs_module.is_empty()
      {
        self.mark_cjs_functions_never_reading_this(idx, exposed);
      }
      // A named call is unbound. Only callers that can supply the exports object
      // as `this` need the dependencies recorded by the scanner.
      let stmts = &mut self.stmt_infos[idx];
      if let Some(refs) = stmts.cjs_receiver_refs.take()
        && exposed.as_ref().is_none_or(|set| set.has_bit(idx))
      {
        if refs.unknown_writes {
          receivers.insert(idx);
        }
        for (stmt, symbol) in refs.dependencies {
          stmts[stmt].referenced_symbols.push(symbol.into());
        }
        for (stmt, symbol) in refs.writes {
          if called.contains(&symbol) || computed_calls.has_bit(idx) {
            receivers.insert(idx);
            // A call to `lib.log()` must not keep an unused function which
            // assigns `this.log`. Put the dependency on the installer.
            let namespace = self.module_table[idx].as_normal().unwrap().namespace_object_ref;
            stmts[stmt].referenced_symbols.push(namespace.into());
          }
        }
      }
      // Inlining runs before tree shaking. A computed write or an unknown method
      // can change any property, even if the statement later drops out.
      for symbol in writes {
        self.global_constant_symbol_map.remove(symbol);
      }
    }
    for idx in receivers {
      for export in self.metas[idx].resolved_exports.values().filter(|e| e.came_from_commonjs) {
        self.global_constant_symbol_map.remove(&export.symbol_ref);
      }
    }
    // Any non-static-ESM consumer (`require()`, `import()`, etc.) or external entry point can
    // obtain and mutate the shared CommonJS exports object without triggering static ESM member
    // write tracking. Bail out CJS constant inlining for those modules (following `DirectCjsReexport`
    // forwarding chains, which pass the same exports object through unchanged).
    // See internal-docs/inline-const/design.md.
    if self.global_constant_symbol_map.values().any(|meta| meta.commonjs_export) {
      if self.options.preserve_modules || self.options.is_dev_mode_enabled() {
        self.global_constant_symbol_map.retain(|_, meta| !meta.commonjs_export);
      } else {
        let mut exposed = IndexBitSet::new(self.module_table.modules.len());
        for &idx in self.entries.keys() {
          self.expose_cjs_reexport_chain(&mut exposed, idx);
        }
        for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
          if module.ast_usage.contains(EcmaModuleAstUsage::DirectCjsReexport) {
            continue;
          }
          for record in &module.import_records {
            if record.kind != ImportKind::Import
              && !(record.kind == ImportKind::Require
                && record.meta.contains(ImportRecordMeta::IsRequireUnused))
              && let Some(target) = record.resolved_module
            {
              self.expose_cjs_reexport_chain(&mut exposed, target);
            }
          }
        }
        if !exposed.is_empty() {
          self.global_constant_symbol_map.retain(|symbol_ref, meta| {
            !(meta.commonjs_export && exposed.has_bit(symbol_ref.owner))
          });
        }
      }
    }
    // A statically resolved namespace member read consumes re-export hops exactly like a named
    // import: without this, a side-effect-free definer reached only through an `export *` barrel
    // by namespace readers leaves the barrel's forwarding hop without retention evidence, and the
    // wrapped barrel's `init_*` never initializes the definer. `collect_frozen_reexport_usage`
    // retains each recorded path while its reading statement is included.
    if strict_execution_order {
      let mut recorded = FxHashSet::default();
      for (module, (_, _, _, _, star_reexport_consumptions, _, _)) in
        self.module_table.modules.iter().zip(&resolved_meta_data)
      {
        for (stmt_info_idx, resolved, steps) in star_reexport_consumptions {
          if !recorded.insert((module.idx(), *stmt_info_idx, *resolved, steps)) {
            continue;
          }
          // Preserve the namespace's forwarding prefix and member hops as one initialization path.
          // See internal-docs/code-splitting/implementation.md.
          let mut path = vec![];
          let mut visited = FxHashSet::default();
          let mut namespace_target = None;
          for (module_idx, export_name) in steps {
            namespace_target = collect_star_reexport_path(
              *module_idx,
              export_name,
              &self.module_table.modules,
              &self.metas,
              &mut path,
              &mut visited,
            );
          }
          if !path.is_empty() {
            self.member_read_star_reexport_paths.push(MemberReadStarReexportPath {
              reader: (module.idx(), *stmt_info_idx),
              resolved: *resolved,
              path,
              namespace_target,
            });
          }
        }
      }
    }
    self.metas.iter_mut().zip(resolved_meta_data).for_each(
      |(
        meta,
        (
          resolved_map,
          folded_namespace_in_checks,
          side_effects_dependency,
          _,
          _,
          deferred_access_targets,
          deferred_namespace_writes,
        ),
      )| {
        meta.resolved_member_expr_refs = resolved_map;
        meta.folded_namespace_in_checks = folded_namespace_in_checks;
        meta.deferred_access_targets = deferred_access_targets;
        meta.deferred_namespace_writes = deferred_namespace_writes;
        meta.dependencies.extend(side_effects_dependency);
      },
    );
  }

  /// Returns the result of `'key' in ns` if `ns` is the namespace object of a module whose
  /// exports are all known at link time.
  fn try_fold_namespace_in_check(&self, namespace_ref: SymbolRef, key: &str) -> Option<bool> {
    let canonical_ref = self.symbols.canonical_ref_for(namespace_ref);
    let module = self.module_table[canonical_ref.owner].as_normal()?;
    let meta = &self.metas[module.idx];
    if (module.namespace_object_ref != canonical_ref
      && meta.deferred_namespace_ref != Some(canonical_ref))
      || matches!(module.exports_kind, ExportsKind::CommonJs)
      || meta.has_dynamic_exports
    {
      return None;
    }
    match meta.sorted_and_non_ambiguous_resolved_exports.get(key) {
      Some(&came_from_commonjs) => (!came_from_commonjs).then_some(true),
      None => Some(false),
    }
  }

  /// Resolves a canonical symbol to the CommonJS (or dynamic-export ESM barrel) module it
  /// references, along with the imported property name (`None` for namespace objects).
  fn resolve_cjs_target_of_canonical(
    &self,
    canonical: SymbolRef,
  ) -> Option<(ModuleIdx, Option<&str>)> {
    let meta = &self.metas[canonical.owner];
    if meta.preserved_cjs_default_ref == Some(canonical) {
      return Some((canonical.owner, Some("default")));
    }
    let alias = self.symbols.get(canonical).namespace_alias.as_ref();
    let alias_prop = alias.map(|alias| alias.property_name.as_str());
    if let Some(&target) = meta.named_import_to_cjs_module.get(&canonical) {
      return Some((target, alias_prop));
    }
    let ns = alias.map_or(canonical, |alias| alias.namespace_ref);
    if let Some(&target) = self.metas[ns.owner].import_record_ns_to_cjs_module.get(&ns) {
      return Some((target, alias_prop));
    }
    if meta.has_dynamic_exports
      && self.module_table[canonical.owner]
        .as_normal()
        .is_some_and(|m| m.namespace_object_ref == canonical)
    {
      return Some((canonical.owner, None));
    }
    None
  }

  /// Lazily collects and caches all non-`"default"` self-aliased property names reachable from an
  /// ESM barrel through its `export *` graph. Only completed sets are inserted, so cycles stay
  /// exact while repeated reads from the same barrel become O(1).
  fn esm_barrel_has_self_alias_prop<'a>(
    &'a self,
    components: &mut CjsSelfAliasComponents<'a>,
    start: ModuleIdx,
    prop: &str,
  ) -> bool {
    if !components.barrel_self_aliased_props.contains_key(&start) {
      let mut props = FxHashSet::default();
      let mut seen = FxHashSet::default();
      let mut stack = smallvec::SmallVec::<[ModuleIdx; 4]>::from_slice(&[start]);
      while let Some(idx) = stack.pop() {
        if !seen.insert(idx) {
          continue;
        }
        if let Some(cached) = components.barrel_self_aliased_props.get(&idx) {
          props.extend(cached.iter().copied());
          continue;
        }
        if let Some(&comp_id) = components.module_component.get(&idx) {
          props.extend(
            components.component_self_aliased_props[comp_id]
              .iter()
              .copied()
              .filter(|&name| name != "default"),
          );
        }
        if let Some(module) = self.module_table[idx].as_normal()
          && !module.exports_kind.is_commonjs()
        {
          stack.extend(module.star_export_module_ids());
        }
      }
      components.barrel_self_aliased_props.insert(start, props);
    }
    components.barrel_self_aliased_props[&start].contains(prop)
  }

  /// Lazily collects and caches non-`"default"` self-aliased property names forwarded by a
  /// CommonJS re-exporter that can reach an ESM module (via `export *` or renamed ESM re-exports).
  fn cjs_reexport_esm_has_self_alias_prop<'a>(
    &'a self,
    components: &mut CjsSelfAliasComponents<'a>,
    start: ModuleIdx,
    prop: &str,
  ) -> bool {
    if !components.cjs_esm_bridge_self_aliased_props.contains_key(&start) {
      let mut props = FxHashSet::default();
      let mut seen = FxHashSet::default();
      let mut stack = smallvec::SmallVec::<[ModuleIdx; 4]>::from_slice(&[start]);
      while let Some(idx) = stack.pop() {
        if !seen.insert(idx) {
          continue;
        }
        if let Some(cached) = components.cjs_esm_bridge_self_aliased_props.get(&idx) {
          props.extend(cached.iter().copied());
          continue;
        }
        if let Some(&comp_id) = components.module_component.get(&idx) {
          props.extend(
            components.component_self_aliased_props[comp_id]
              .iter()
              .copied()
              .filter(|&name| name != "default"),
          );
        }
        let Some(module) = self.module_table[idx].as_normal() else { continue };
        if module.exports_kind.is_commonjs() {
          if module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
            for &rec_idx in &module.cjs_reexport_import_record_ids {
              if let Some(dep) = module.import_records[rec_idx].resolved_module {
                stack.push(dep);
              }
            }
          }
        } else {
          stack.extend(module.star_export_module_ids());
          for (export_name, local_export) in &module.named_exports {
            if local_export.came_from_commonjs {
              continue;
            }
            let canonical = self.symbols.canonical_ref_for(local_export.referenced);
            if let Some((target, alias_prop)) = self.resolve_cjs_target_of_canonical(canonical) {
              let exposes_cjs_obj = match alias_prop {
                None | Some("default") => true,
                Some(alias_name) => {
                  components.module_component.get(&target).is_some_and(|&c| {
                    components.component_self_aliased_props[c].contains(alias_name)
                  }) || (components.has_non_default_self_alias
                    && self.metas[target].has_dynamic_exports
                    && self.module_table[target]
                      .as_normal()
                      .is_some_and(|m| !m.exports_kind.is_commonjs())
                    && self.esm_barrel_has_self_alias_prop(components, target, alias_name))
                }
              };
              if exposes_cjs_obj {
                props.insert(export_name.as_str());
              }
            } else if self.module_table[canonical.owner].as_normal().is_some_and(|owner| {
              !owner.exports_kind.is_commonjs() && owner.namespace_object_ref == canonical
            }) {
              props.insert(export_name.as_str());
            }
          }
        }
      }
      components.cjs_esm_bridge_self_aliased_props.insert(start, props);
    }
    components.cjs_esm_bridge_self_aliased_props[&start].contains(prop)
  }

  /// Returns whether `prop` is `"default"` or a self-aliased property on `target`'s connected
  /// CommonJS re-export component (following `export *` barrels for dynamic-export ESM targets
  /// even if the barrel also sits in another component, and CJS-to-ESM bridges).
  fn is_component_self_alias_prop<'a>(
    &'a self,
    components: &mut CjsSelfAliasComponents<'a>,
    target: ModuleIdx,
    prop: &str,
  ) -> bool {
    if prop == "default" {
      return true;
    }
    let Some(module) = self.module_table[target].as_normal() else {
      return false;
    };
    if !module.exports_kind.is_commonjs() {
      if !components.has_non_default_self_alias {
        return false;
      }
      if let Some(&comp_id) = components.module_component.get(&target)
        && components.component_self_aliased_props[comp_id].contains(prop)
      {
        return true;
      }
      if self.metas[target].has_dynamic_exports {
        return self.esm_barrel_has_self_alias_prop(components, target, prop);
      }
      return false;
    }
    if let Some(&comp_id) = components.module_component.get(&target)
      && components.component_self_aliased_props[comp_id].contains(prop)
    {
      return true;
    }
    if components.has_cjs_reexport_to_esm
      && module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport)
    {
      return self.cjs_reexport_esm_has_self_alias_prop(components, target, prop);
    }
    false
  }

  /// Returns whether calling `target.<prop>(...)` (with `target`'s exports object as `this`) is
  /// proven to invoke an unmodified, receiver-insensitive CommonJS export on the component's unique
  /// leaf, so it cannot mutate `this` or alter `default`.
  fn is_safe_cjs_receiver_call(
    &self,
    components: &CjsSelfAliasComponents<'_>,
    target: ModuleIdx,
    prop: &str,
  ) -> bool {
    let Some(&comp_id) = components.module_component.get(&target) else {
      return false;
    };
    let Some(safe_leaf) = components.component_safe_receiver_leaf[comp_id] else {
      return false;
    };
    if !self.module_table[target]
      .as_normal()
      .is_some_and(|module| module.exports_kind.is_commonjs())
    {
      return false;
    }
    let Some(resolved) = self.metas[target].resolved_exports.get(prop) else {
      return false;
    };
    resolved.came_from_commonjs
      && resolved.cjs_conflicting_symbol_refs.is_none()
      && resolved.potentially_ambiguous_symbol_refs.is_none()
      && resolved.symbol_ref.owner == safe_leaf
      && resolved.symbol_ref.flags(&self.symbols).is_some_and(|flags| {
        flags.contains(SymbolRefFlags::CjsFunctionNeverReadsThis)
          && !flags.contains(SymbolRefFlags::CjsWrittenViaThis)
      })
  }

  /// Builds the CommonJS re-export adjacency graph and collects per-component self-aliased
  /// property names and receiver-call stability for components participating in
  /// `CjsDefaultOverwrittenWithSelf`.
  fn collect_cjs_self_alias_components(&self) -> CjsSelfAliasComponents<'_> {
    let shares_cjs_exports_object = |idx: ModuleIdx| {
      self.module_table[idx].as_normal().is_some_and(|module| {
        module.exports_kind.is_commonjs()
          || self.metas[idx].resolved_exports.contains_key("module.exports")
      })
    };

    let mut cjs_reexport_adj: FxHashMap<ModuleIdx, smallvec::SmallVec<[ModuleIdx; 2]>> =
      FxHashMap::default();
    let mut self_override_seeds = Vec::new();
    let mut has_cjs_reexport_to_esm = false;
    for module in self.module_table.modules.iter().filter_map(|module| module.as_normal()) {
      if module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
        if module.ast_usage.contains(EcmaModuleAstUsage::CjsDefaultOverwrittenWithSelf) {
          self_override_seeds.push(module.idx);
        }
        for &rec_idx in &module.cjs_reexport_import_record_ids {
          if let Some(target) = module.import_records[rec_idx].resolved_module {
            cjs_reexport_adj.entry(module.idx).or_default().push(target);
            if shares_cjs_exports_object(target) {
              cjs_reexport_adj.entry(target).or_default().push(module.idx);
            }
            if self.module_table[target]
              .as_normal()
              .is_some_and(|dep| !dep.exports_kind.is_commonjs())
            {
              has_cjs_reexport_to_esm = true;
            }
          }
        }
      }
    }

    let mut module_component: FxHashMap<ModuleIdx, usize> = FxHashMap::default();
    let mut component_self_aliased_props: Vec<FxHashSet<&str>> = Vec::new();
    let mut component_safe_receiver_leaf: Vec<Option<ModuleIdx>> = Vec::new();
    let mut has_non_default_self_alias = false;
    for seed in self_override_seeds {
      if module_component.contains_key(&seed) {
        continue;
      }
      let comp_id = component_self_aliased_props.len();
      let mut props: FxHashSet<&str> = FxHashSet::default();
      let mut allows_safe_calls = true;
      let mut safe_leaf = None;
      let mut stack = vec![seed];
      while let Some(idx) = stack.pop() {
        if module_component.insert(idx, comp_id).is_some() {
          continue;
        }
        if let Some(module) = self.module_table[idx].as_normal() {
          if let Some(usage) = module.ecma_view.cjs_prop_alias_usage.as_deref() {
            props.extend(usage.self_aliased_props.iter().map(CompactStr::as_str));
          }
          if !module.exports_kind.is_commonjs() {
            allows_safe_calls = false;
          } else if module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
            let reexporter_preserves_callables = !module.ast_usage.intersects(
              EcmaModuleAstUsage::MayHaveCjsDefault
                | EcmaModuleAstUsage::CjsReexportMayAlterCallables,
            ) && module
              .ecma_view
              .cjs_prop_alias_usage
              .as_deref()
              .is_none_or(|usage| usage.escaping_prop_reads.is_empty())
              && !module.cjs_reexport_import_record_ids.is_empty()
              && module.cjs_reexport_import_record_ids.iter().all(|&rec_idx| {
                module.import_records[rec_idx].resolved_module.is_some_and(|dep| {
                  self.module_table[dep]
                    .as_normal()
                    .is_some_and(|dep_mod| dep_mod.exports_kind.is_commonjs())
                })
              });
            if !reexporter_preserves_callables {
              allows_safe_calls = false;
            }
          } else if module.ast_usage.contains(EcmaModuleAstUsage::CjsWritableDefault)
            && safe_leaf.is_none()
          {
            safe_leaf = Some(idx);
          } else {
            allows_safe_calls = false;
          }
        } else {
          allows_safe_calls = false;
        }
        if let Some(neighbors) = cjs_reexport_adj.get(&idx) {
          stack.extend(neighbors.iter().copied().filter(|&next| shares_cjs_exports_object(next)));
        }
      }
      has_non_default_self_alias |= props.iter().any(|&prop| prop != "default");
      component_self_aliased_props.push(props);
      component_safe_receiver_leaf.push(allows_safe_calls.then_some(safe_leaf).flatten());
    }

    CjsSelfAliasComponents {
      cjs_reexport_adj,
      module_component,
      component_self_aliased_props,
      component_safe_receiver_leaf,
      has_non_default_self_alias,
      has_cjs_reexport_to_esm,
      barrel_self_aliased_props: FxHashMap::default(),
      cjs_esm_bridge_self_aliased_props: FxHashMap::default(),
    }
  }

  /// Collects modules whose shared CommonJS exports object can be mutated or have its
  /// `default` descriptor altered by any consumer outside safe re-export forwarding chains
  /// (e.g. sibling `require()`, dynamic `import()`, entries, ESM writes/escapes/receiver calls,
  /// or re-exporters that write/leak `default`). Propagates across `cjs_reexport_import_record_ids`
  /// so mutations to a leaf or any wrapper sharing that object invalidate every alias.
  fn collect_externally_mutable_cjs_exports(&self) -> IndexBitSet<ModuleIdx> {
    let mut components = self.collect_cjs_self_alias_components();

    let mut externally_mutable = IndexBitSet::new(self.module_table.modules.len());
    let mut pending = Vec::new();
    let mark = |set: &mut IndexBitSet<ModuleIdx>, stack: &mut Vec<ModuleIdx>, idx: ModuleIdx| {
      if set.set_bit(idx) {
        stack.push(idx);
      }
    };

    for &entry_idx in self.entries.keys() {
      mark(&mut externally_mutable, &mut pending, entry_idx);
    }

    for module in self.module_table.modules.iter().filter_map(|module| module.as_normal()) {
      let is_safe_cjs_reexporter = module.exports_kind.is_commonjs()
        && module.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport)
        && !module.ast_usage.contains(EcmaModuleAstUsage::MayHaveCjsDefault)
        && module
          .ecma_view
          .cjs_prop_alias_usage
          .as_deref()
          .is_none_or(|usage| usage.escaping_prop_reads.is_empty());
      for (rec_idx, rec) in module.import_records.iter_enumerated() {
        let Some(target) = rec.resolved_module else { continue };
        match rec.kind {
          ImportKind::Import | ImportKind::HotAccept => {}
          ImportKind::Require => {
            if !(is_safe_cjs_reexporter && module.cjs_reexport_import_record_ids.contains(&rec_idx))
            {
              mark(&mut externally_mutable, &mut pending, target);
            }
          }
          _ => {
            mark(&mut externally_mutable, &mut pending, target);
          }
        }
      }

      let deferred_cjs_namespace_imports = &self.metas[module.idx].deferred_cjs_namespace_imports;
      for stmt_info in self.stmt_infos[module.idx].iter() {
        for reference in &stmt_info.referenced_symbols {
          match reference {
            SymbolOrMemberExprRef::Symbol(symbol_ref) => {
              if let Some(&rec_idx) = deferred_cjs_namespace_imports.get(symbol_ref) {
                if let Some(target) = module.import_records[rec_idx].resolved_module {
                  mark(&mut externally_mutable, &mut pending, target);
                }
                continue;
              }
              let canonical = self.symbols.canonical_ref_for(*symbol_ref);
              if let Some((target, alias_prop)) = self.resolve_cjs_target_of_canonical(canonical) {
                if alias_prop.is_none_or(|prop| {
                  self.is_component_self_alias_prop(&mut components, target, prop)
                }) {
                  mark(&mut externally_mutable, &mut pending, target);
                }
              } else if self.module_table[canonical.owner].as_normal().is_some_and(|owner| {
                !owner.exports_kind.is_commonjs() && owner.namespace_object_ref == canonical
              }) {
                mark(&mut externally_mutable, &mut pending, canonical.owner);
              }
            }
            SymbolOrMemberExprRef::MemberExpr(member_expr_ref) => {
              if member_expr_ref.prop_and_span_list.is_empty()
                && module.ecma_view.namespace_in_checks.contains_key(&member_expr_ref.node_id)
              {
                continue;
              }
              let (mut canonical, deferred_cjs_target) = if let Some(&rec_idx) =
                deferred_cjs_namespace_imports.get(&member_expr_ref.object_ref)
              {
                (
                  module.import_records[rec_idx].namespace_ref,
                  module.import_records[rec_idx].resolved_module,
                )
              } else {
                (self.symbols.canonical_ref_for(member_expr_ref.object_ref), None)
              };
              let mut cursor = 0;
              if deferred_cjs_target.is_none() {
                while cursor < member_expr_ref.prop_and_span_list.len() {
                  let Some(owner) = self.module_table[canonical.owner].as_normal() else { break };
                  if owner.namespace_object_ref != canonical || owner.exports_kind.is_commonjs() {
                    break;
                  }
                  let name = &member_expr_ref.prop_and_span_list[cursor].name;
                  let Some(export) = self.metas[owner.idx].resolved_exports.get(name) else {
                    break;
                  };
                  if export.came_from_commonjs {
                    break;
                  }
                  canonical = self.symbols.canonical_ref_for(export.symbol_ref);
                  cursor += 1;
                }
              }
              let rem_props = &member_expr_ref.prop_and_span_list[cursor..];
              let cjs_target = deferred_cjs_target
                .map(|target| (target, None))
                .or_else(|| self.resolve_cjs_target_of_canonical(canonical));
              if let Some((target, alias_prop)) = cjs_target {
                let target_is_exports_obj = alias_prop.is_none_or(|prop| {
                  self.is_component_self_alias_prop(&mut components, target, prop)
                });
                if member_expr_ref.is_write {
                  mark(&mut externally_mutable, &mut pending, target);
                } else if target_is_exports_obj {
                  // A call whose receiver is the shared exports object (or its namespace, e.g.
                  // `sibling.reset()`, `ns.default.__defineGetter__(...)`, or optional/tagged
                  // calls) passes a mutable `this` that can alter descriptors or replace `default`,
                  // unless the selected property is an unmodified receiver-insensitive leaf export.
                  let called_prop = member_expr_ref
                    .is_callee
                    .then(|| match (alias_prop.is_some(), rem_props) {
                      (_, [prop]) => Some(prop.name.as_str()),
                      (false, [first, prop]) if first.name == "default" => Some(prop.name.as_str()),
                      _ => None,
                    })
                    .flatten();
                  let calls_on_exports_obj = called_prop
                    .is_some_and(|prop| !self.is_safe_cjs_receiver_call(&components, target, prop));
                  let leaks_exports_obj = match (alias_prop.is_some(), rem_props) {
                    (_, []) => true,
                    (false, [first, second, ..]) if first.name == "default" => self
                      .is_component_self_alias_prop(&mut components, target, second.name.as_str()),
                    (_, [first, ..]) => self.is_component_self_alias_prop(
                      &mut components,
                      target,
                      first.name.as_str(),
                    ),
                  };
                  if calls_on_exports_obj || leaks_exports_obj {
                    mark(&mut externally_mutable, &mut pending, target);
                  }
                }
              } else if let Some(owner) = self.module_table[canonical.owner].as_normal()
                && !owner.exports_kind.is_commonjs()
                && owner.namespace_object_ref == canonical
                && (rem_props.is_empty() || member_expr_ref.is_write)
              {
                mark(&mut externally_mutable, &mut pending, owner.idx);
              }
            }
          }
        }
      }
    }

    while let Some(idx) = pending.pop() {
      if let Some(neighbors) = components.cjs_reexport_adj.get(&idx) {
        for &next in neighbors {
          mark(&mut externally_mutable, &mut pending, next);
        }
      }
      if let Some(module) = self.module_table[idx].as_normal()
        && !module.exports_kind.is_commonjs()
      {
        for star_target in module.star_export_module_ids() {
          mark(&mut externally_mutable, &mut pending, star_target);
        }
        for export in self.metas[idx].resolved_exports.values() {
          let canonical = self.symbols.canonical_ref_for(export.symbol_ref);
          if let Some((target, alias_prop)) = self.resolve_cjs_target_of_canonical(canonical) {
            if alias_prop
              .is_none_or(|prop| self.is_component_self_alias_prop(&mut components, target, prop))
            {
              mark(&mut externally_mutable, &mut pending, target);
            }
          } else if self.module_table[canonical.owner].as_normal().is_some_and(|owner| {
            !owner.exports_kind.is_commonjs() && owner.namespace_object_ref == canonical
          }) {
            mark(&mut externally_mutable, &mut pending, canonical.owner);
          }
        }
      }
    }

    externally_mutable
  }

  /// Collect the JSON-module default exports in `stmt_infos` that must NOT be split into their
  /// per-key named exports, because the live default object is observably mutated or escapes.
  ///
  /// The `data.foo` → split-`foo`-export rewrite (see `resolve_member_expr_refs`) is only sound
  /// while every reference to the default object is a plain `data.<key>` read. Once the object is
  /// mutated (`data.foo = ...`) or escapes — aliased (`const o = data`), passed to a function
  /// (`f(data)`), indexed dynamically (`data[k]`), returned, ... — the split exports may diverge
  /// from the live object, so the whole default has to stay materialized and the access left as-is.
  ///
  /// This scans a single module; the caller unions the results across the whole graph, since a
  /// mutation/escape in one module invalidates the optimization for reads of the same JSON default
  /// in any other module (e.g. through a re-exporting wrapper).
  fn collect_non_splittable_json_defaults(&self, stmt_infos: &StmtInfos) -> FxHashSet<SymbolRef> {
    let mut non_splittable = FxHashSet::default();
    for stmt_info in stmt_infos.iter() {
      for reference in &stmt_info.referenced_symbols {
        if let Some(json_default) = self.json_default_made_non_splittable_by(reference) {
          non_splittable.insert(json_default);
        }
      }
    }
    non_splittable
  }

  /// If `reference` makes a JSON default non-splittable (mutation or escape, see
  /// [`Self::collect_non_splittable_json_defaults`]), return that default's canonical `SymbolRef`.
  fn json_default_made_non_splittable_by(
    &self,
    reference: &SymbolOrMemberExprRef,
  ) -> Option<SymbolRef> {
    match reference {
      // A bare reference to the binding (anything other than a static `x.key` access) means the
      // default object flows somewhere we can't track: an alias (`const o = data`), a call
      // argument (`f(data)`), a dynamic index (`data[k]`, which also covers computed writes
      // `data[k] = ...`), a `return`, etc. Any of these may mutate or alias it, so bail. Static
      // `data.key` accesses are recorded as `MemberExpr` (below), never as a bare `Symbol`, so
      // this does not disable the optimization for the case it targets.
      SymbolOrMemberExprRef::Symbol(symbol_ref) => self.json_default_canonical_ref(*symbol_ref),
      SymbolOrMemberExprRef::MemberExpr(member_expr_ref) => {
        // Reads (`data.key`) are exactly the optimizable use — never bail on them.
        if !member_expr_ref.is_write {
          return None;
        }
        match member_expr_ref.object_ref_type {
          // `data.key = ...` where `data` is a default-imported JSON object, possibly reached
          // through a named re-export (`export { default as data } from './x.json'`).
          MemberExprObjectReferencedType::Default | MemberExprObjectReferencedType::Named => {
            self.json_default_canonical_ref(member_expr_ref.object_ref)
          }
          // `ns.default.key = ...` — the mutated object is the namespace's default export.
          MemberExprObjectReferencedType::Namespace
            if member_expr_ref
              .prop_and_span_list
              .first()
              .is_some_and(|prop| prop.name.as_str() == "default") =>
          {
            let canonical_ref = self.symbols.canonical_ref_for(member_expr_ref.object_ref);
            let is_json_namespace =
              self.module_table[canonical_ref.owner].as_normal().is_some_and(|module| {
                matches!(module.module_type, ModuleType::Json)
                  && module.namespace_object_ref == canonical_ref
              });
            if !is_json_namespace {
              return None;
            }
            self.metas[canonical_ref.owner]
              .resolved_exports
              .get("default")
              .map(|export| self.symbols.canonical_ref_for(export.symbol_ref))
          }
          MemberExprObjectReferencedType::Namespace => None,
        }
      }
    }
  }

  /// Canonicalize `symbol_ref` and return it iff it resolves to a JSON module's `default` export.
  fn json_default_canonical_ref(&self, symbol_ref: SymbolRef) -> Option<SymbolRef> {
    let canonical_ref = self.symbols.canonical_ref_for(symbol_ref);
    let is_json_default =
      self.module_table[canonical_ref.owner].as_normal().is_some_and(|module| {
        matches!(module.module_type, ModuleType::Json)
          && self.metas[canonical_ref.owner].resolved_exports.get("default").is_some_and(
            |default_export| {
              self.symbols.canonical_ref_for(default_export.symbol_ref) == canonical_ref
            },
          )
      });
    is_json_default.then_some(canonical_ref)
  }
}

struct BindImportsAndExportsContext<'a> {
  pub index_modules: &'a IndexModules,
  pub import_cycles: &'a ImportCycles,
  pub metas: &'a mut LinkingMetadataVec,
  pub symbol_db: &'a mut SymbolRefDb,
  pub options: &'a SharedOptions,
  pub diagnostics: Diagnostics,
  pub external_import_binding_merger:
    FxHashMap<ModuleIdx, FxHashMap<CompactStr, IndexSet<SymbolRef>>>,
  pub external_import_namespace_merger: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  /// The source phase imports of each external module: `import source x from 'ext'`.
  pub external_import_source_merger: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  pub side_effects_modules: &'a FxHashSet<ModuleIdx>,
  pub normal_symbol_exports_chain_map: &'a mut FxHashMap<SymbolRef, Vec<SymbolRef>>,
  pub star_reexport_records_by_imported_symbol: &'a mut FxHashMap<SymbolRef, Vec<StarReexportPath>>,
  pub lazy_barrel_uncertain_bindings: Vec<SymbolRef>,
}

impl BindImportsAndExportsContext<'_> {
  fn match_imports_with_exports(&mut self, module_idx: ModuleIdx) {
    let Module::Normal(module) = &self.index_modules[module_idx] else {
      return;
    };
    let is_esm = matches!(self.options.format, OutputFormat::Esm);
    // Reused across all named imports of this module. `match_import_with_export` always starts
    // from an empty stack (and the ambiguous-reexport recursion gets its own cloned stack), so
    // clearing before each call preserves behavior while reusing this allocation instead of
    // allocating a fresh `Vec` per import.
    let mut matching_ctx = MatchingContext { tracker_stack: Vec::new() };
    for (imported_as_ref, named_import) in &module.named_imports {
      let match_import_span = tracing::trace_span!(
        "MATCH_IMPORT",
        module_id = module.stable_id.as_str(),
        imported_specifier = named_import.imported.to_string()
      );
      let _enter = match_import_span.enter();

      let rec = &module.import_records[named_import.record_idx];
      let Some(resolved_module_idx) = rec.resolved_module else {
        // Lazy barrel skipped this record.
        self.lazy_barrel_uncertain_bindings.push(*imported_as_ref);
        continue;
      };
      if self.options.is_strict_execution_order_enabled()
        && let Specifier::Literal(name) = &named_import.imported
      {
        record_star_reexport_path(
          resolved_module_idx,
          name,
          *imported_as_ref,
          self.index_modules,
          self.metas,
          self.star_reexport_records_by_imported_symbol,
        );
      }
      let is_external = matches!(self.index_modules[resolved_module_idx], Module::External(_));

      if is_esm && is_external {
        match named_import.imported {
          // `import defer * as ns from 'ext'` keeps its own binding: the output declares it with
          // `import defer` (ESM) or as a lazy namespace (CommonJS), never merged with an eager one.
          Specifier::Star if rec.is_defer_phase() => {}
          // A source phase import binds the source of the external, not its `default` export,
          // so it is merged apart from the `default` imports of the same external. Re-exported
          // and local bindings are merged per chunk in `merge_external_import_symbols`, so
          // cross-chunk references keep flowing through normal chunk exports.
          // See internal-docs/source-phase-imports/implementation.md.
          Specifier::Literal(_) if rec.is_source_phase() => {
            self
              .external_import_source_merger
              .entry(resolved_module_idx)
              .or_default()
              .insert(*imported_as_ref);
          }
          Specifier::Star => {
            self
              .external_import_namespace_merger
              .entry(resolved_module_idx)
              .or_default()
              .insert(*imported_as_ref);
          }
          Specifier::Literal(ref name)
            if self.metas[module_idx]
              .resolved_exports
              .iter()
              .all(|(_, resolved_export)| resolved_export.symbol_ref != *imported_as_ref) =>
          {
            self
              .external_import_binding_merger
              .entry(resolved_module_idx)
              .or_default()
              .entry(name.clone())
              .or_default()
              .insert(*imported_as_ref);
          }
          Specifier::Literal(_) => {}
        }
      }
      matching_ctx.tracker_stack.clear();
      let ret = self.match_import_with_export(
        &mut matching_ctx,
        ImportTracker {
          importer: module_idx,
          importee: resolved_module_idx,
          imported: named_import.imported.clone(),
          imported_as: *imported_as_ref,
        },
      );

      tracing::trace!(result = ret.kind_name(), "matched import with export");
      if ret.is_lazy_barrel_uncertain() {
        self.lazy_barrel_uncertain_bindings.push(*imported_as_ref);
      }
      match ret {
        MatchImportKind::Cycle { importer, imported } => {
          self.diagnostics.push(BuildDiagnostic::circular_reexport(
            self.index_modules[importer].id().to_string(),
            imported.to_string(),
          ));
        }
        MatchImportKind::Ambiguous { symbol_ref, potentially_ambiguous_symbol_refs } => {
          let importee = self.index_modules[resolved_module_idx].stable_id().to_string();

          let mut exporter = Vec::with_capacity(potentially_ambiguous_symbol_refs.len() + 1);
          if let Some(owner) = self.index_modules[symbol_ref.owner].as_normal() {
            if let Specifier::Literal(name) = &named_import.imported {
              if let Some(named_export) = owner.named_exports.get(name) {
                exporter.push(AmbiguousExternalNamespaceModule {
                  source: owner.source.clone(),
                  module_id: owner.id.to_string(),
                  stable_id: owner.stable_id.to_string(),
                  span_of_identifier: named_export.span,
                });
              }
            }
          }

          exporter.extend(potentially_ambiguous_symbol_refs.iter().filter_map(|&symbol_ref| {
            let normal_module = self.index_modules[symbol_ref.owner].as_normal()?;
            if let Specifier::Literal(name) = &named_import.imported {
              let named_export = normal_module.named_exports.get(name)?;
              return Some(AmbiguousExternalNamespaceModule {
                source: normal_module.source.clone(),
                module_id: normal_module.id.to_string(),
                stable_id: normal_module.stable_id.to_string(),
                span_of_identifier: named_export.span,
              });
            }

            None
          }));

          if exporter.is_empty() {
            self.diagnostics.push(BuildDiagnostic::missing_export(
              module.id.to_string(),
              module.stable_id.to_string(),
              self.index_modules[resolved_module_idx].id().to_string(),
              self.index_modules[resolved_module_idx].stable_id().to_string(),
              module.source.clone(),
              named_import.imported.to_string(),
              named_import.span_imported,
              None,
            ));
          } else {
            self.diagnostics.push(BuildDiagnostic::ambiguous_external_namespace(
              named_import.imported.to_string(),
              importee,
              AmbiguousExternalNamespaceModule {
                source: module.source.clone(),
                module_id: module.id.to_string(),
                stable_id: module.stable_id.to_string(),
                span_of_identifier: named_import.span_imported,
              },
              exporter,
            ));
          }
        }
        MatchImportKind::Normal(MatchImportKindNormal { symbol, reexports })
        | MatchImportKind::LazyBarrelUnknown(MatchImportKindNormal { symbol, reexports })
        | MatchImportKind::LazyBarrelMaybeAmbiguous(MatchImportKindNormal { symbol, reexports }) => {
          for r in &reexports {
            if self.side_effects_modules.contains(&r.owner) {
              self.metas[module_idx].dependencies.insert(r.owner);
            }
          }
          self.normal_symbol_exports_chain_map.insert(*imported_as_ref, reexports);

          self.symbol_db.link(*imported_as_ref, symbol);
        }
        MatchImportKind::Namespace { namespace_ref } => {
          self.symbol_db.link(*imported_as_ref, namespace_ref);
        }
        MatchImportKind::NormalAndNamespace { namespace_ref, alias } => {
          // For `export { default as lib }`, the import record that points to
          // the CommonJS object belongs to the barrel, not to the caller.
          if alias == "default"
            && namespace_ref.owner != module_idx
            && let Some(flags) = imported_as_ref.flags(self.symbol_db)
          {
            let uses = *flags
              & (SymbolRefFlags::HasComputedMemberWrite
                | SymbolRefFlags::HasComputedMemberCall
                | SymbolRefFlags::CjsObjectEscapes);
            if !uses.is_empty() {
              namespace_ref.flags_mut(self.symbol_db).insert(uses);
            }
          }
          self.symbol_db.get_mut(*imported_as_ref).namespace_alias =
            Some(NamespaceAlias { property_name: alias, namespace_ref });

          // Propagate JSX flags from the imported symbol to its namespace_ref.
          // When we have: `import React from './cjs-module'; <React.Fragment/>`
          // `React` has UsedAsJSXMemberExprRoot, but the rendered binding is
          // the namespace_ref (`import_react`). Since namespace_ref is a facade
          // (generated) symbol, we promote it to MustStartWithCapitalLetterForJSX
          // so the renamer uppercases it (e.g. `Import_react`).
          if imported_as_ref.flags(self.symbol_db).is_some_and(|flags| {
            flags.intersects(
              SymbolRefFlags::MustStartWithCapitalLetterForJSX
                | SymbolRefFlags::UsedAsJSXMemberExprRoot,
            )
          }) {
            let ns_flags = namespace_ref.flags_mut(self.symbol_db);
            *ns_flags |= SymbolRefFlags::MustStartWithCapitalLetterForJSX;
          }
        }
        MatchImportKind::NoMatch => {
          let importee = &self.index_modules[resolved_module_idx];
          let is_ts_like_importing_ts_like =
            matches!(
              importee.as_normal().map(|m| &m.module_type),
              Some(ModuleType::Ts | ModuleType::Tsx)
            ) && matches!(module.module_type, ModuleType::Ts | ModuleType::Tsx);
          let diagnostic = BuildDiagnostic::missing_export(
            module.id.to_string(),
            module.stable_id.to_string(),
            importee.id().to_string(),
            importee.stable_id().to_string(),
            module.source.clone(),
            named_import.imported.to_string(),
            named_import.span_imported,
            is_ts_like_importing_ts_like.then(|| format!("If you meant to import a type rather than a value, make sure to add the `type` modifier (e.g. `import {{ type Foo }} from '{}'`).", rec.module_request))
          );
          self.diagnostics.push(diagnostic);
        }
      }
    }
  }

  fn advance_import_tracker(&self, ctx: &MatchingContext) -> ImportStatus {
    let tracker = ctx.current_tracker();
    let importer = &self.index_modules[tracker.importer]
      .as_normal()
      .expect("only normal module can be importer");
    let named_import = &importer.named_imports[&tracker.imported_as];

    // Is this an external file?
    let Some(importee_id) = importer.import_records[named_import.record_idx].resolved_module else {
      return ImportStatus::NoMatch {};
    };

    let importee = match &self.index_modules[importee_id] {
      Module::Normal(importee) => importee.as_ref(),
      Module::External(external) => return ImportStatus::External(external.namespace_ref),
    };

    // Is this a named import of a file without any exports?
    debug_assert!(
      matches!(importee.exports_kind, ExportsKind::Esm | ExportsKind::CommonJs)
        || importee.meta.has_lazy_export()
        || importee.module_type == ModuleType::Empty
    );
    // TODO: Deal with https://github.com/evanw/esbuild/blob/109449e5b80886f7bc7fc7e0cee745a0221eef8d/internal/linker/linker.go#L3062-L3072

    if matches!(importee.exports_kind, ExportsKind::CommonJs) {
      // The preserved ESM chunk already exports module.exports as its default. Bind to it
      // directly so a reader in a cycle can use it before the importer's own body runs.
      if let Some(symbol) = self.metas[importee.idx].preserved_cjs_default_ref
        && importer.should_consider_node_esm_spec_for_static_import()
        && matches!(&named_import.imported, Specifier::Literal(name) if name == "default")
        && !self.import_cycles.imports_finish_before_evaluation(self.index_modules, importer.idx)
        && !self.import_cycles.same_cycle(self.index_modules, importer.idx, importee.idx)
      {
        return ImportStatus::Found { symbol, potentially_ambiguous_export_star_refs: vec![] };
      }
      return ImportStatus::CommonJS;
    }

    match &named_import.imported {
      Specifier::Star => ImportStatus::Found {
        // `import defer * as ns` reads the deferred namespace object of the module.
        symbol: self.metas[importee_id]
          .deferred_namespace_ref
          .filter(|_| importer.import_records[named_import.record_idx].is_defer_phase())
          .unwrap_or(importee.namespace_object_ref),
        // owner: importee_id,
        potentially_ambiguous_export_star_refs: vec![],
      },
      Specifier::Literal(literal_imported) => {
        match self.metas[importee_id].resolved_exports.get(literal_imported) {
          Some(export) => {
            if export.came_from_commonjs {
              ImportStatus::DynamicFallbackWithCommonjsReference {
                namespace_ref: importee.namespace_object_ref,
                commonjs_symbol: export.symbol_ref,
              }
            } else {
              ImportStatus::Found {
                // owner: importee_id,
                symbol: export.symbol_ref,
                potentially_ambiguous_export_star_refs: export
                  .potentially_ambiguous_symbol_refs
                  .as_deref()
                  .cloned()
                  .unwrap_or_default(),
              }
            }
          }
          _ => {
            if self.metas[importee_id].has_dynamic_exports {
              ImportStatus::DynamicFallback { namespace_ref: importee.namespace_object_ref }
            } else if self.options.experimental.is_lazy_barrel_enabled()
              && literal_imported.as_str() != "default"
              && has_skipped_star_export(self.index_modules, importee_id, &mut FxHashSet::default())
            {
              ImportStatus::MaybeInSkippedStarExport
            } else {
              ImportStatus::NoMatch
            }
          }
        }
      }
    }
  }

  /// The external module's binding a match resolves to, if any (see `ExternalBinding`). One
  /// binding takes several shapes here: walking a re-export of an external import stops at the
  /// re-exporting module's own binding (`Normal`), while a star branch resolved through
  /// `ImportStatus::External` yields the branch module's binding (`Normal`) or, when the output
  /// format doesn't keep ESM imports, a read off the external namespace.
  fn external_binding_of<'k>(&'k self, kind: &'k MatchImportKind) -> Option<ExternalBinding<'k>> {
    let (namespace_ref, imported) = match kind {
      MatchImportKind::Normal(MatchImportKindNormal { symbol, .. })
      | MatchImportKind::LazyBarrelMaybeAmbiguous(MatchImportKindNormal { symbol, .. }) => {
        return ExternalBinding::of(self.index_modules, *symbol);
      }
      MatchImportKind::Namespace { namespace_ref } => (namespace_ref, None),
      MatchImportKind::NormalAndNamespace { namespace_ref, alias } => {
        (namespace_ref, Some(alias.as_str()))
      }
      MatchImportKind::Cycle { .. }
      | MatchImportKind::Ambiguous { .. }
      | MatchImportKind::LazyBarrelUnknown(_)
      | MatchImportKind::NoMatch => return None,
    };
    self.index_modules[namespace_ref.owner]
      .is_external()
      .then_some(ExternalBinding { module: namespace_ref.owner, imported })
  }

  /// Whether two star branches resolve to the same binding, which is what `ResolveExport`
  /// requires of an export that isn't ambiguous.
  fn is_same_binding(&self, a: &MatchImportKind, b: &MatchImportKind) -> bool {
    let (a_external, b_external) = (self.external_binding_of(a), self.external_binding_of(b));
    if a_external.is_some() || b_external.is_some() {
      return a_external == b_external;
    }
    if let (Some(a_normal), Some(b_normal)) = (a.normal_binding(), b.normal_binding()) {
      return a_normal == b_normal;
    }
    a == b
  }

  /// Apply `ResolveExport`'s null-cycle rule to the collected star branches. Cycle branches are
  /// dropped from the agreement set: `ResolveExport` skips a star branch that resolves to null
  /// instead of failing the whole lookup. Walking a cycle also re-visits the same module once per
  /// lap, which collects the surviving branches repeatedly — those duplicates would otherwise
  /// show up as repeated exporters, and repeated files, in the ambiguity diagnostic. An
  /// insertion-ordered map keeps source order for the "first branch wins" rule and the first
  /// collection's promotion state while deduplicating in linear time, since a name supplied by N
  /// distinct `export *` sources would otherwise make the scan quadratic.
  ///
  /// When the primary path was itself a cycle it resolves to null, so the binding is whatever the
  /// remaining branches say: per `ResolveExport` the first non-null branch wins and the rest only
  /// have to agree with it. The promoted branch's state is returned (its prefix already spliced
  /// into the result) so the caller can realign the collection module's cached winner.
  fn promote_first_surviving_star_branch(
    ret: MatchImportKind,
    ambiguous_results: Vec<(MatchImportKind, StarBranchPromotion)>,
  ) -> (MatchImportKind, DedupedStarBranches, Option<StarBranchPromotion>) {
    let mut deduped_ambiguous_results = DedupedStarBranches::default();
    for (result, promotion_state) in ambiguous_results {
      if !matches!(result, MatchImportKind::Cycle { .. }) {
        deduped_ambiguous_results.entry(result).or_insert(promotion_state);
      }
    }

    let (ret, promoted) = if matches!(ret, MatchImportKind::Cycle { .. }) {
      if let Some((mut promoted, mut promotion)) = deduped_ambiguous_results.shift_remove_index(0) {
        if let MatchImportKind::Normal(normal)
        | MatchImportKind::LazyBarrelUnknown(normal)
        | MatchImportKind::LazyBarrelMaybeAmbiguous(normal) = &mut promoted
        {
          let mut reexports = std::mem::take(&mut promotion.reexports_prefix);
          reexports.append(&mut normal.reexports);
          normal.reexports = reexports;
        }
        (promoted, Some(promotion))
      } else {
        (ret, None)
      }
    } else {
      (ret, None)
    };

    (ret, deduped_ambiguous_results, promoted)
  }

  /// Match one `export *` candidate for the name `tracker` is looking up.
  fn match_star_branch(
    &mut self,
    ctx: &MatchingContext,
    tracker: &ImportTracker,
    reexports: &[SymbolRef],
    ambiguous_ref: SymbolRef,
  ) -> (MatchImportKind, StarBranchPromotion) {
    let ambiguous_ref_owner = self.index_modules[ambiguous_ref.owner].as_normal().unwrap();
    let mut reexports_prefix = reexports.to_vec();
    let result = match ambiguous_ref_owner.named_imports.get(&ambiguous_ref) {
      Some(another_named_import) => {
        let rec = &ambiguous_ref_owner.import_records[another_named_import.record_idx];
        match rec.resolved_module {
          Some(resolved_module_idx) => {
            reexports_prefix.push(another_named_import.imported_as);
            self.match_import_with_export(
              &mut MatchingContext { tracker_stack: ctx.tracker_stack.clone() },
              ImportTracker {
                importer: ambiguous_ref_owner.idx,
                importee: resolved_module_idx,
                imported: another_named_import.imported.clone(),
                imported_as: another_named_import.imported_as,
              },
            )
          }
          // Lazy barrel skipped this candidate's record.
          None => MatchImportKind::LazyBarrelUnknown(MatchImportKindNormal {
            symbol: ambiguous_ref,
            reexports: vec![],
          }),
        }
      }
      None => {
        MatchImportKind::Normal(MatchImportKindNormal { symbol: ambiguous_ref, reexports: vec![] })
      }
    };
    let promotion = StarBranchPromotion {
      reexports_prefix,
      export: ambiguous_ref,
      star_module: tracker.importee,
      imported: tracker.imported.clone(),
    };
    (result, promotion)
  }

  /// Links an import of an external module.
  fn match_external_import(
    &self,
    tracker: &ImportTracker,
    named_import: &NamedImport,
    importer_record: &ResolvedImportRecord,
    symbol_ref: SymbolRef,
  ) -> MatchImportKind {
    if self.options.format.keep_esm_import_export_syntax() {
      // Imports from external modules should not be converted to CommonJS
      // if the output format preserves the original ES6 import statements
      return MatchImportKind::Normal(MatchImportKindNormal {
        symbol: tracker.imported_as,
        reexports: vec![],
      });
    }

    // CommonJS output, a module of a deferred closure: the import reads the binding of its own
    // record, which the module assigns at the position of the import, in its init
    // (`lazy_external_import_stmt`). Thus, the external loads when the module evaluates. A
    // re-export chain from another module ends at this binding, and that module calls the init of
    // this module before it reads it. The link target keeps the module that wrote the import: a
    // link to the shared namespace of the external cannot, because `SymbolRefDb::link` compresses
    // the path.
    let namespace_ref = if matches!(self.options.format, OutputFormat::Cjs)
      && self.metas[tracker.importer].wrapped_by_import_defer
      && !importer_record.is_defer_phase()
    {
      importer_record.namespace_ref
    } else {
      symbol_ref
    };
    match &tracker.imported {
      Specifier::Star => MatchImportKind::Namespace {
        // `import defer * as ns from 'ext'` in CommonJS output links to the deferred namespace
        // object of the record, like a CommonJS module.
        namespace_ref: self.metas[tracker.importer]
          .deferred_cjs_namespaces
          .get(&named_import.record_idx)
          .map_or(namespace_ref, |ns| ns.symbol_ref),
      },
      Specifier::Literal(alias) => {
        MatchImportKind::NormalAndNamespace { namespace_ref, alias: alias.clone() }
      }
    }
  }

  fn match_import_with_export(
    &mut self,
    ctx: &mut MatchingContext,
    mut tracker: ImportTracker,
  ) -> MatchImportKind {
    let tracking_span = tracing::trace_span!(
      "TRACKING_MATCH_IMPORT",
      importer = self.index_modules[tracker.importer].stable_id().as_str(),
      importee = self.index_modules[tracker.importee].stable_id().as_str(),
      imported_specifier = tracker.imported.to_string()
    );
    let _enter = tracking_span.enter();

    let mut ambiguous_results = vec![];
    let mut reexports = vec![];
    // The ambiguous-branch recursion below inherits a clone of the caller's stack, so a cycle can
    // match a frame belonging to the *outer* request. Resolving that as null is still right for
    // THIS request, but such a resolution is context-dependent and must not be persisted into the
    // context-free `resolved_exports` cache: standalone, the collection module may resolve the
    // name to a different branch, or find it ambiguous. Frames at `stack_base` and beyond were
    // pushed by this invocation, so only a cycle hitting them justifies the cache write below.
    let stack_base = ctx.tracker_stack.len();
    let mut cycle_in_own_frames = false;
    let ret = loop {
      if let Some(matched) = ctx.tracker_stack.iter().rposition(|prev| {
        prev.importer == tracker.importer && prev.imported_as == tracker.imported_as
      }) {
        // ResolveExport treats an in-progress (module, binding) request as null.
        cycle_in_own_frames = matched >= stack_base;
        break MatchImportKind::Cycle {
          importer: tracker.importer,
          imported: tracker.imported.clone(),
        };
      }
      ctx.tracker_stack.push(tracker.clone());
      let import_status = self.advance_import_tracker(ctx);
      tracing::trace!(status = import_status.kind_name(), "advanced import tracker");
      let importer = &self.index_modules[tracker.importer];
      let named_import = &importer.as_normal().unwrap().named_imports[&tracker.imported_as];
      let importer_record = &importer.as_normal().unwrap().import_records[named_import.record_idx];

      let kind = match import_status {
        ImportStatus::CommonJS => match &tracker.imported {
          Specifier::Star => MatchImportKind::Namespace {
            // `import defer * as ns` links to the deferred namespace object of the record.
            namespace_ref: self.metas[tracker.importer]
              .deferred_cjs_namespaces
              .get(&named_import.record_idx)
              .map_or(importer_record.namespace_ref, |ns| ns.symbol_ref),
          },
          Specifier::Literal(alias) => MatchImportKind::NormalAndNamespace {
            namespace_ref: importer_record.namespace_ref,
            alias: alias.clone(),
          },
        },
        ImportStatus::DynamicFallback { namespace_ref } => match &tracker.imported {
          Specifier::Star => MatchImportKind::Namespace { namespace_ref },
          Specifier::Literal(alias) => {
            MatchImportKind::NormalAndNamespace { namespace_ref, alias: alias.clone() }
          }
        },
        ImportStatus::DynamicFallbackWithCommonjsReference { namespace_ref, commonjs_symbol } => {
          self.metas[tracker.importee].included_commonjs_export_symbol.insert(commonjs_symbol);
          match &tracker.imported {
            Specifier::Star => MatchImportKind::Namespace { namespace_ref },
            Specifier::Literal(alias) => {
              MatchImportKind::NormalAndNamespace { namespace_ref, alias: alias.clone() }
            }
          }
        }
        ImportStatus::NoMatch => {
          break MatchImportKind::NoMatch;
        }
        ImportStatus::MaybeInSkippedStarExport => {
          // Stop at this import: it becomes the result, so it is not part of the re-export chain.
          reexports.pop_if(|last| *last == tracker.imported_as);
          break MatchImportKind::LazyBarrelUnknown(MatchImportKindNormal {
            symbol: tracker.imported_as,
            reexports,
          });
        }
        ImportStatus::Found { symbol, potentially_ambiguous_export_star_refs } => {
          for ambiguous_ref in &potentially_ambiguous_export_star_refs {
            let branch = self.match_star_branch(ctx, &tracker, &reexports, *ambiguous_ref);
            ambiguous_results.push(branch);
          }

          // If this is a re-export of another import, continue for another
          // iteration of the loop to resolve that import as well
          let owner = &self.index_modules[symbol.owner];
          if let Some(another_named_import) = owner.as_normal().unwrap().named_imports.get(&symbol)
          {
            let rec = &owner.as_normal().unwrap().import_records[another_named_import.record_idx];
            if let Some(resolved_module_idx) = rec.resolved_module {
              match &self.index_modules[resolved_module_idx] {
                Module::External(_) => {
                  // CommonJS output: when `symbol.owner` loads the external lazily (either via
                  // `import defer * as ns` or inside a deferred closure's init wrapper), the
                  // binding lives on `symbol.owner` and is initialized when its init runs (see
                  // `match_external_import` and `is_lazy_external_import`). Keep the forwarding
                  // chain so tree shaking retains the intermediate re-exports that call that init.
                  let reexports = if matches!(self.options.format, OutputFormat::Cjs)
                    && (rec.is_defer_phase() || self.metas[symbol.owner].wrapped_by_import_defer)
                  {
                    reexports
                  } else {
                    vec![]
                  };
                  break MatchImportKind::Normal(MatchImportKindNormal {
                    symbol: another_named_import.imported_as,
                    reexports,
                  });
                }
                Module::Normal(importee) => {
                  tracker.importee = importee.idx;
                  tracker.importer = owner.idx();
                  tracker.imported = another_named_import.imported.clone();
                  tracker.imported_as = another_named_import.imported_as;
                  reexports.push(another_named_import.imported_as);
                  continue;
                }
              }
            }
            // Lazy barrel skipped this re-export's record.
            break MatchImportKind::LazyBarrelUnknown(MatchImportKindNormal { symbol, reexports });
          }

          break MatchImportKind::Normal(MatchImportKindNormal { symbol, reexports });
        }
        ImportStatus::External(symbol_ref) => {
          self.match_external_import(&tracker, named_import, importer_record, symbol_ref)
        }
      };
      break kind;
    };

    tracing::trace!(
      ambiguous_results = ambiguous_results.len(),
      result = ret.kind_name(),
      "matched import with export"
    );
    let (ret, deduped_ambiguous_results, promoted) =
      Self::promote_first_surviving_star_branch(ret, ambiguous_results);

    // An unknown candidate can't be compared, but the others still have to agree with each other.
    let mut candidates = deduped_ambiguous_results
      .keys()
      .filter(|kind| !matches!(kind, MatchImportKind::LazyBarrelUnknown(_)));
    let first = if matches!(ret, MatchImportKind::LazyBarrelUnknown(_)) {
      candidates.next()
    } else {
      Some(&ret)
    };
    if let Some(first) = first
      && let Some(symbol_ref) = first.bound_symbol()
      && candidates.clone().any(|kind| !self.is_same_binding(kind, first))
    {
      return MatchImportKind::Ambiguous {
        symbol_ref,
        potentially_ambiguous_symbol_refs: Box::new(
          candidates.filter_map(MatchImportKind::bound_symbol).collect(),
        ),
      };
    }

    // A star-exporting module on the walked chain cached the cycle branch as its
    // `resolved_exports` winner (`add_exports_for_export_star` records the first branch in source
    // order — the one this walk just found circular), and module interfaces are generated from
    // that raw winner (e.g. the per-module exports under `preserveModules`), so re-point it at
    // the promoted branch. The write targets the module the branch was collected from: that is
    // the module whose cached winner is stale. The loop-final `tracker.importee` is merely where
    // the lap closed — for cycles longer than one named hop it is a different module whose own
    // direct export must not be clobbered. `cycle_in_own_frames` keeps context-dependent
    // resolutions (cycles against an outer request's frames) out of the cache. Per slot the write
    // is idempotent — the promoted branch for a given (module, name) is deterministic — but a
    // cycle threading several star modules only gets the collection module realigned; the other
    // stale winners on the lap are a known limitation of this cache design.
    if cycle_in_own_frames
      && matches!(&ret, MatchImportKind::Normal(_))
      && let Some(StarBranchPromotion { export, star_module, imported, .. }) = promoted
      && let Specifier::Literal(imported) = &imported
      && let Some(resolved_export) = self.metas[star_module].resolved_exports.get_mut(imported)
    {
      resolved_export.symbol_ref = export;
    }

    // The resolved `export *` candidates agree, but a skipped one may point to a different binding.
    let ret = match ret {
      MatchImportKind::Normal(normal)
        if deduped_ambiguous_results.keys().any(MatchImportKind::is_lazy_barrel_uncertain) =>
      {
        MatchImportKind::LazyBarrelMaybeAmbiguous(normal)
      }
      ret => ret,
    };

    if let Module::Normal(importee) = &self.index_modules[tracker.importee] {
      if (self.options.shim_missing_exports || matches!(importee.module_type, ModuleType::Empty))
        && matches!(ret, MatchImportKind::NoMatch)
      {
        match &tracker.imported {
          Specifier::Star => unreachable!("star should always exist, no need to shim"),
          Specifier::Literal(imported) => {
            let shimmed_symbol_ref = shim_missing_export(
              importee,
              imported,
              &mut self.metas[tracker.importee],
              self.symbol_db,
              &mut self.diagnostics,
              self.options.shim_missing_exports
                && self.options.checks.contains(EventKindSwitcher::ShimmedExport),
            );
            return MatchImportKind::Normal(MatchImportKindNormal {
              symbol: shimmed_symbol_ref,
              reexports: vec![],
            });
          }
        }
      }
    }

    ret
  }
}

/// Whether `module_idx`, or any loaded module reached through its `export *` records, has an
/// `export *` record that lazy barrel skipped. Only lazy barrel leaves `resolved_module` empty.
fn has_skipped_star_export(
  modules: &IndexModules,
  module_idx: ModuleIdx,
  visited: &mut FxHashSet<ModuleIdx>,
) -> bool {
  if !visited.insert(module_idx) {
    return false;
  }
  let Module::Normal(module) = &modules[module_idx] else {
    return false;
  };
  module.import_records.iter().any(|rec| {
    rec.meta.contains(ImportRecordMeta::IsExportStar)
      && rec
        .resolved_module
        .is_none_or(|star_module_idx| has_skipped_star_export(modules, star_module_idx, visited))
  })
}

fn shim_missing_export(
  module: &NormalModule,
  exported_name: &CompactStr,
  meta: &mut LinkingMetadata,
  symbols: &mut SymbolRefDb,
  diagnostics: &mut Diagnostics,
  warn: bool,
) -> SymbolRef {
  *meta.shimmed_missing_exports.entry(exported_name.clone()).or_insert_with(|| {
    if warn {
      diagnostics
        .push(BuildDiagnostic::shimmed_export(module.id.to_string(), exported_name.to_string()));
    }
    let mut name = legitimize_identifier_name(exported_name);
    if !none_preserved_keyword_or_global_object_ext(&name) {
      name = Cow::Owned(format!("_{name}"));
    }
    symbols.create_facade_root_symbol_ref(module.idx, &name)
  })
}

pub(super) fn record_star_reexport_path(
  module_idx: ModuleIdx,
  export_name: &CompactStr,
  imported_as_ref: SymbolRef,
  modules: &IndexModules,
  metas: &LinkingMetadataVec,
  records_by_imported_symbol: &mut FxHashMap<SymbolRef, Vec<StarReexportPath>>,
) {
  let mut records = vec![];
  let mut visited = FxHashSet::default();
  let namespace_target =
    collect_star_reexport_path(module_idx, export_name, modules, metas, &mut records, &mut visited);
  if records.is_empty() {
    return;
  }
  let path = StarReexportPath { records, namespace_target };
  let paths = records_by_imported_symbol.entry(imported_as_ref).or_default();
  if !paths.contains(&path) {
    paths.push(path);
  }
}

fn collect_star_reexport_path(
  module_idx: ModuleIdx,
  export_name: &CompactStr,
  modules: &IndexModules,
  metas: &LinkingMetadataVec,
  path: &mut Vec<(ModuleIdx, ImportRecordIdx)>,
  visited: &mut FxHashSet<(ModuleIdx, CompactStr)>,
) -> Option<ModuleIdx> {
  if !visited.insert((module_idx, export_name.clone())) {
    return None;
  }
  let module = modules[module_idx].as_normal()?;
  let (record_idx, next_export_name) = if let Some(record_idx) =
    metas[module_idx].star_export_record_by_name.get(export_name).copied()
  {
    (record_idx, export_name.clone())
  } else {
    let named_export = module.named_exports.get(export_name)?;
    let named_import = module.named_imports.get(&named_export.referenced)?;
    let Specifier::Literal(next_export_name) = &named_import.imported else {
      path.push((module_idx, named_import.record_idx));
      return module.import_records[named_import.record_idx].resolved_module;
    };
    (named_import.record_idx, next_export_name.clone())
  };
  path.push((module_idx, record_idx));
  let importee_idx = module.import_records[record_idx].resolved_module?;
  collect_star_reexport_path(importee_idx, &next_export_name, modules, metas, path, visited)
}

/// Returns the `ASSIGN_TO_IMPORT` error when the prop at `cursor` is the target of a namespace
/// member write (`ns.foo = 1`). The scanner reports this only when `ns` comes from `import * as`.
#[inline]
fn namespace_member_write_error(
  module: &NormalModule,
  member_expr_ref: &MemberExprRef,
  cursor: usize,
  meta: &LinkingMetadata,
  symbols: &SymbolRefDb,
) -> Option<BuildDiagnostic> {
  if cursor + 1 != member_expr_ref.prop_and_span_list.len() {
    return None;
  }
  let prop = &member_expr_ref.prop_and_span_list[cursor];
  match member_expr_ref.write_target? {
    MemberExprWriteKind::Assign => {}
    // Deleting a name that the namespace does not export is legal and returns `true`, so let the
    // caller handle `delete ns.missing` like a read of a missing export.
    MemberExprWriteKind::Delete => {
      let is_exported =
        meta.resolved_exports.get(&prop.name).is_some_and(|export| !export.came_from_commonjs)
          && meta.sorted_and_non_ambiguous_resolved_exports.contains_key(&prop.name);
      if !is_exported {
        return None;
      }
    }
  }
  Some(BuildDiagnostic::assign_to_import(
    module.id.as_arc_str().clone(),
    module.source.clone(),
    prop.span,
    ArcStr::from(prop.name.as_str()),
    module.named_imports.get(&member_expr_ref.object_ref).map(|import| import.span_imported),
    Some(ArcStr::from(member_expr_ref.object_ref.name(symbols))),
  ))
}

/// Identifies stock React CommonJS development builds whose `enqueueTask` helper
/// inspects `module[...]` dynamically without touching `module.exports`, `__esModule`,
/// or `default`.
fn is_audited_react_cjs_dev_build(module: &NormalModule) -> bool {
  if !module.exports_kind.is_commonjs() {
    return false;
  }
  let Some(package_json) = module.originative_resolved_id.package_json.as_ref() else {
    return false;
  };
  if package_json.name() != Some("react") {
    return false;
  }
  let Some(rel_path) = package_json
    .realpath()
    .parent()
    .and_then(|root| module.originative_resolved_id.id.as_path()?.strip_prefix(root).ok())
  else {
    return false;
  };
  rel_path == Path::new("cjs/react.development.js")
    || rel_path == Path::new("cjs/react.react-server.development.js")
    || rel_path == Path::new("cjs/react.shared-subset.development.js")
}

/// Checks whether a bundled CommonJS target and original imported name match an audited public
/// React export whose implementation does not observe `this`. Inherited properties (such as
/// `toString` / `hasOwnProperty`), receiver-sensitive exports (`Component`, `PureComponent`),
/// and unaudited subpaths (such as `react-dom/test-utils` or `react-dom/lib/*`) fall through to
/// the general CommonJS checks.
fn is_audited_react_cjs_export(module: &NormalModule, property_name: &str) -> Option<bool> {
  if !module.exports_kind.is_commonjs() {
    return None;
  }
  let package_json = module.originative_resolved_id.package_json.as_ref()?;
  let pkg_name = package_json.name()?;
  if !matches!(pkg_name, "react" | "react-dom" | "react-compiler-runtime") {
    return None;
  }
  let rel_path = module
    .originative_resolved_id
    .id
    .as_path()?
    .strip_prefix(package_json.realpath().parent()?)
    .ok()?;

  Some(match pkg_name {
    "react" => match rel_path.to_str()? {
      "index.js" | "react.react-server.js" | "react.shared-subset.js" => {
        is_audited_react_main_export(property_name)
      }
      "jsx-runtime.js" | "jsx-runtime.react-server.js" => matches!(property_name, "jsx" | "jsxs"),
      "jsx-dev-runtime.js" | "jsx-dev-runtime.react-server.js" => property_name == "jsxDEV",
      "compiler-runtime.js" => property_name == "c",
      _ => false,
    },
    "react-dom" => match rel_path.to_str()? {
      "index.js" | "react-dom.react-server.js" => is_audited_react_dom_main_export(property_name),
      "client.js" | "client.react-server.js" => {
        matches!(property_name, "createRoot" | "hydrateRoot")
      }
      "profiling.js" | "profiling.react-server.js" => {
        matches!(property_name, "createRoot" | "hydrateRoot")
          || is_audited_react_dom_main_export(property_name)
      }
      "server.js"
      | "server.node.js"
      | "server.browser.js"
      | "server.edge.js"
      | "server.bun.js"
      | "server.react-server.js" => matches!(
        property_name,
        "renderToNodeStream"
          | "renderToPipeableStream"
          | "renderToReadableStream"
          | "renderToStaticMarkup"
          | "renderToStaticNodeStream"
          | "renderToString"
          | "resume"
          | "resumeToPipeableStream"
      ),
      "static.js"
      | "static.node.js"
      | "static.browser.js"
      | "static.edge.js"
      | "static.react-server.js" => matches!(
        property_name,
        "prerender"
          | "prerenderToNodeStream"
          | "resumeAndPrerender"
          | "resumeAndPrerenderToNodeStream"
      ),
      _ => false,
    },
    "react-compiler-runtime" => rel_path == Path::new("dist/index.js") && property_name == "c",
    _ => false,
  })
}

fn is_audited_react_main_export(property_name: &str) -> bool {
  matches!(
    property_name,
    "act"
      | "addTransitionType"
      | "cache"
      | "cacheSignal"
      | "captureOwnerStack"
      | "cloneElement"
      | "createContext"
      | "createElement"
      | "createFactory"
      | "createRef"
      | "forwardRef"
      | "isValidElement"
      | "lazy"
      | "memo"
      | "startTransition"
      | "use"
      | "useActionState"
      | "useCallback"
      | "useContext"
      | "useDebugValue"
      | "useDeferredValue"
      | "useEffect"
      | "useEffectEvent"
      | "useId"
      | "useImperativeHandle"
      | "useInsertionEffect"
      | "useLayoutEffect"
      | "useMemo"
      | "useOptimistic"
      | "useReducer"
      | "useRef"
      | "useState"
      | "useSyncExternalStore"
      | "useTransition"
  )
}

fn is_audited_react_dom_main_export(property_name: &str) -> bool {
  matches!(
    property_name,
    "createPortal"
      | "findDOMNode"
      | "flushSync"
      | "hydrate"
      | "preconnect"
      | "prefetchDNS"
      | "preinit"
      | "preinitModule"
      | "preload"
      | "preloadModule"
      | "render"
      | "requestFormReset"
      | "unmountComponentAtNode"
      | "unstable_batchedUpdates"
      | "useFormState"
      | "useFormStatus"
  )
}
