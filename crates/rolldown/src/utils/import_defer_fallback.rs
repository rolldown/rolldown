//! The decision, once for each build, whether the build keeps the deferred evaluation of
//! `import defer`. See internal-docs/import-defer/implementation.md ("Whole-build fallback").

use std::cell::OnceCell;

use oxc::diagnostics::LabeledSpan;
use oxc_index::IndexVec;
use rolldown_common::{
  EcmaModuleAstUsage, ExportsKind, ExternalModule, ImportKind, ImportRecordMeta, IndexModules,
  MatchGroupName, MatchGroupTest, Module, ModuleIdx, ModuleType, NormalModule,
  NormalizedBundlerOptions, OutputFormat, ResolvedImportRecord, StmtEvalFlags,
  side_effects::DeterminedSideEffects,
};
use rolldown_error::{BuildDiagnostic, EventKind};
use rolldown_utils::{IndexBitSet, node_builtin::is_node_like_builtin};
use rustc_hash::FxHashSet;

use crate::{
  stages::scan_stage::NormalizedScanStageOutput,
  utils::prepare_build_context::has_non_recursive_dependency_capture,
};

/// Decides if the build keeps the deferred evaluation of each `import defer`. It runs after the
/// scan and before the link stage, on all modules of the build.
///
/// The scanner keeps the results of an eager import and saves the deferred results in
/// `EcmaView::import_defer_scan`. A build that keeps the deferral gets the saved results here. A
/// fallback keeps the eager scan results and warns for each lowered import. An async-order
/// fallback can split chunks to let the native loader start independent dependencies.
///
/// Returns the `assign_to_import` errors of a build that lowers the deferred imports.
pub fn apply_import_defer_support(
  output: &mut NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
) -> Result<(), Vec<BuildDiagnostic>> {
  if !options.experimental.is_import_defer_enabled() {
    return Ok(());
  }
  let has_deferred_import = output
    .module_table
    .modules
    .iter()
    .filter_map(Module::as_normal)
    .any(|module| module.import_records.iter().any(ResolvedImportRecord::is_defer_phase));
  if !has_deferred_import {
    return Ok(());
  }
  match unsupported_reason(output, options) {
    None => {
      keep_deferral(output);
      Ok(())
    }
    Some(reason) => lower_deferred_imports(output, &reason, options),
  }
}

/// Why a build does not keep the deferred evaluation. Each reason is a feature that the link and
/// generate stages do not support for `import defer` yet.
#[derive(Debug)]
enum UnsupportedReason {
  NonRecursiveGroups,
  SerialAsyncImports(ModuleIdx),
  PreservedImporterCycle(ModuleIdx),
  /// A deferred import evaluates this external module, and the output format evaluates it before
  /// the first access (`deferred_closures`).
  ExternalModule(ModuleIdx, OutputFormat),
  /// This module is outside the deferred closures. It has a deferred import of a module that
  /// reaches a top-level `await`, and a later import of a module outside the closures.
  ImportAfterAsyncDeferredImport(ModuleIdx),
}

impl UnsupportedReason {
  /// The warning for a static deferred import, and the warning for an `import.defer()` call.
  fn messages(&self, modules: &IndexModules) -> (String, String) {
    let condition = match self {
      Self::NonRecursiveGroups => {
        "a code splitting group sets `includeDependenciesRecursively: false`, so the chunks can import each other in a cycle"
          .to_string()
      }
      Self::SerialAsyncImports(idx) => format!(
        "the imports in `{}` can start a later dependency while a top-level `await` is pending, but deferred initialization would wait for them in sequence",
        modules[*idx].stable_id()
      ),
      Self::PreservedImporterCycle(idx) => format!(
        "`preserveModules` is on and a static import cycle can access the deferred namespace in `{}` before its runtime helpers load",
        modules[*idx].stable_id()
      ),
      Self::ExternalModule(idx, OutputFormat::Esm) => format!(
        "a deferred import evaluates the external module `{}`, and `esm` output imports that module at the start of the chunk",
        modules[*idx].stable_id()
      ),
      Self::ExternalModule(idx, OutputFormat::Cjs) => format!(
        "a deferred import evaluates the external module `{}` through `export *`, and the `cjs` output file of an entry module loads the external modules of its `export *` when the file loads",
        modules[*idx].stable_id()
      ),
      Self::ExternalModule(idx, format) => format!(
        "a deferred import evaluates the external module `{}`, and `{format}` output gets that module as a global or as a wrapper argument",
        modules[*idx].stable_id()
      ),
      Self::ImportAfterAsyncDeferredImport(idx) => format!(
        "an import in `{}` comes after a deferred import of a module that has a top-level `await` or imports one",
        modules[*idx].stable_id()
      ),
    };
    (
      format!(
        "`import defer` is currently lowered to a normal import, because {condition}. This changes execution timing because side effects run immediately instead of when the deferred import is first used. `experimental.importDefer` does not keep the deferred evaluation in this build yet."
      ),
      format!(
        "`import.defer()` is currently lowered to `import()`, because {condition}. This changes execution timing because the module evaluates when it loads instead of when its namespace is first used. `experimental.importDefer` does not keep the deferred evaluation in this build yet."
      ),
    )
  }
}

fn unsupported_reason(
  output: &mut NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
) -> Option<UnsupportedReason> {
  let closures = match deferred_closures(output, options) {
    Ok(closures) => closures,
    Err(external) => return Some(UnsupportedReason::ExternalModule(external, options.format)),
  };
  if options.manual_code_splitting.as_ref().is_some_and(has_non_recursive_dependency_capture)
    && !can_isolate_group_dependencies(output, options, &closures)
  {
    return Some(UnsupportedReason::NonRecursiveGroups);
  }
  if options.preserve_modules
    && let Some(module) = preserved_importer_cycle(output, options, &closures)
  {
    return Some(UnsupportedReason::PreservedImporterCycle(module));
  }
  let mut concurrent = vec![];
  let mut eager_siblings = FxHashSet::default();
  if let Some(reason) =
    unsupported_async_import_order(output, options, &closures, &mut concurrent, &mut eager_siblings)
  {
    return Some(reason);
  }
  // Only wrappers in a build that keeps deferral use the syntactic
  // flag. The eager scan and its incremental cache stay unchanged.
  // See internal-docs/import-defer/implementation.md#top-level-await.
  for idx in closures.index_of_one().chain(eager_siblings) {
    let module = output.module_table.modules[idx].as_normal_mut().unwrap();
    if let Some(span) =
      module.ecma_view.import_defer_scan.as_mut().and_then(|scan| scan.erased_tla.take())
    {
      module.ecma_view.ast_usage.insert(EcmaModuleAstUsage::TopLevelAwait);
      output.tla_module_count += 1;
      output.tla_keyword_span_map.insert(idx, span);
    }
  }
  for idx in concurrent {
    let module = output.module_table.modules[idx].as_normal_mut().unwrap();
    module.ecma_view.import_defer_scan.get_or_insert_default().concurrent_dependencies = true;
  }
  None
}

fn has_syntactic_tla(module: &NormalModule) -> bool {
  module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait)
    || module.import_defer_scan.as_ref().is_some_and(|scan| scan.erased_tla.is_some())
}

/// A group can create a cycle even in an acyclic source graph:
/// entry -> group -> dependency placed in the entry. We can split off the
/// dependency if it only declares lazy wrappers and cannot reach any group.
/// See internal-docs/import-defer/implementation.md#whole-build-fallback.
fn can_isolate_group_dependencies(
  output: &NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
  closures: &IndexBitSet<ModuleIdx>,
) -> bool {
  let Some(config) = &options.manual_code_splitting else { return true };
  let modules = &output.module_table.modules;
  let mut matches = FxHashSet::default();
  let mut recursive = false;
  let groups = config.groups.as_deref().unwrap_or_default();
  for group in groups {
    if config.captures_dependencies(group) {
      recursive = true;
      continue;
    }
    // Over-approximate the final membership. Size, name and tag filters
    // can only shrink it. Don't run grouping callbacks during the scan.
    let Some(MatchGroupTest::Regex(test)) = &group.test else { return false };
    for module in modules.iter().filter_map(Module::as_normal) {
      if module.idx != output.runtime.id() && test.matches(module.id.as_str()) {
        matches.insert(module.idx);
      }
    }
  }

  let mut stack = Vec::new();
  for &idx in &matches {
    let module = modules[idx].as_normal().unwrap();
    if module
      .import_records
      .iter()
      .any(|rec| rec.resolved_module.is_some_and(|dep| modules[dep].is_normal()))
    {
      // A recursive group could take a descendant and an importer together.
      if recursive || !closures.has_bit(idx) || options.is_dev_mode_enabled() {
        return false;
      }
      stack.push(idx);
    }
  }
  // With no internal dependencies the group already captures everything
  // recursion would have added. The runtime is assigned before any group.
  if stack.is_empty() {
    return true;
  }
  // Direct edges inside a single fixed group remain inside the chunk.
  // A minSize can still drop the whole group, which is safe too.
  let one_chunk = matches!(groups, [group] if matches!(group.name, MatchGroupName::Static(_))
    && !group.entries_aware.unwrap_or(false)
    && group.tags.is_none()
    && group.max_size.or(config.max_size).is_none()
    && group.min_share_count.or(config.min_share_count).is_none()
    && group.min_module_size.or(config.min_module_size).is_none()
    && group.max_module_size.or(config.max_module_size).is_none());
  let mut visited = FxHashSet::default();
  while let Some(idx) = stack.pop() {
    if !visited.insert(idx) {
      continue;
    }
    let Some(module) = modules[idx].as_normal() else { return false };
    if !matches!(
      module.module_type,
      ModuleType::Js | ModuleType::Jsx | ModuleType::Ts | ModuleType::Tsx
    ) || module.exports_kind.is_commonjs()
      || has_syntactic_tla(module)
    {
      return false;
    }
    for rec in &module.import_records {
      let Some(dep) = rec.resolved_module else { return false };
      if rec.kind != ImportKind::Import
        || rec.is_defer_phase()
        || (matches.contains(&dep) && !(one_chunk && matches.contains(&idx)))
      {
        return false;
      }
      stack.push(dep);
    }
  }
  !output.entry_points.iter().any(|entry| visited.contains(&entry.idx))
}

/// A sibling in an eager cycle can call an exported function or read a re-exported namespace
/// before the deferred host and its helpers load. In preserved ESM we can load
/// declaration-only hosts first. See internal-docs/import-defer/implementation.md.
fn preserved_importer_cycle(
  output: &mut NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
  closures: &IndexBitSet<ModuleIdx>,
) -> Option<ModuleIdx> {
  let modules = &output.module_table.modules;
  let mut cycles = None;
  let mut candidates = modules
    .iter()
    .filter_map(Module::as_normal)
    .filter(|module| {
      module.import_records.iter().any(|rec| {
        rec.kind == ImportKind::Import
          && rec.is_defer_phase()
          && rec.resolved_module.is_some_and(|idx| modules[idx].is_normal())
      })
    })
    .filter(|module| {
      module.named_exports.iter().any(|(name, export)| {
        // An anonymous default function has a synthetic export symbol.
        (name.as_str() == "default" && output.symbol_ref_db.is_facade_symbol(export.referenced))
          || export.referenced.is_declared_by_function(&output.symbol_ref_db)
          || module
            .named_imports
            .get(&export.referenced)
            .is_some_and(|import| module.import_records[import.record_idx].is_defer_phase())
      })
    })
    .filter(|module| {
      cycles
        .get_or_insert_with(|| crate::utils::eager_import_cycle_modules(modules))
        .contains(&module.idx)
    })
    .map(|module| module.idx)
    .collect::<Vec<_>>();
  let cycles = cycles?;
  candidates.sort_unstable_by_key(|&idx| modules[idx].stable_id());

  // Every file along these paths contains only lazy wrappers and namespace
  // declarations. An external request can suspend or run user code. A cycle
  // can return to the reader before the namespace declaration has executed.
  // A CommonJS leaf declares its proxy with its factory. A require edge
  // could return to a caller before that declaration has run.
  let mut seen = FxHashSet::default();
  let mut stack = Vec::new();
  for &idx in &candidates {
    // An order wrapper can also place the cyclic import on a separate
    // entry facade, before the implementation loads.
    if !options.format.is_esm()
      || options.is_dev_mode_enabled()
      || options.is_strict_execution_order_enabled()
      || closures.has_bit(idx)
    {
      return Some(idx);
    }
    stack.extend(modules[idx].import_records().iter().filter_map(|rec| {
      rec.resolved_module.filter(|&target| {
        rec.kind == ImportKind::Import && rec.is_defer_phase() && modules[target].is_normal()
      })
    }));
    while let Some(target) = stack.pop() {
      if !seen.insert(target) {
        continue;
      }
      let Some(module) = modules[target].as_normal() else { return Some(idx) };
      if cycles.contains(&target)
        || !matches!(
          module.module_type,
          ModuleType::Js | ModuleType::Jsx | ModuleType::Ts | ModuleType::Tsx
        )
        || !(module.exports_kind == ExportsKind::Esm
          || (module.exports_kind == ExportsKind::CommonJs && module.import_records.is_empty()))
        || module.meta.has_lazy_export()
        || has_syntactic_tla(module)
      {
        return Some(idx);
      }
      for rec in &module.import_records {
        if rec.kind != ImportKind::Import
          || rec.is_defer_phase()
          || rec.resolved_module == Some(target)
        {
          return Some(idx);
        }
        let Some(dep) = rec.resolved_module else { return Some(idx) };
        stack.push(dep);
      }
    }
  }
  for importer in candidates {
    let module = output.module_table.modules[importer].as_normal_mut().unwrap();
    module.ecma_view.import_defer_scan.get_or_insert_default().preload_hosts = true;
  }
  None
}

/// Only count eager requests before the first bundled or deferred request.
/// A later import can be separated by a side effect or the start of a
/// top-level await. Check every entry, since a different entry may be the
/// first to load a shared chunk. External IDs include their import attributes.
/// See internal-docs/import-defer/implementation.md#external-modules.
fn initial_external_imports(output: &NormalizedScanStageOutput) -> FxHashSet<ModuleIdx> {
  let modules = &output.module_table.modules;
  let mut common: Option<FxHashSet<ModuleIdx>> = None;
  for entry in &output.entry_points {
    let mut initial = FxHashSet::default();
    for rec in
      modules[entry.idx].import_records().iter().filter(|rec| rec.kind == ImportKind::Import)
    {
      let Some(idx) = rec.resolved_module else { break };
      if rec.is_defer_phase() || rec.is_source_phase() || !modules[idx].is_external() {
        break;
      }
      initial.insert(idx);
    }
    if let Some(previous) = &common {
      initial.retain(|idx| previous.contains(idx));
    }
    if initial.is_empty() {
      return initial;
    }
    common = Some(initial);
  }
  common.unwrap_or_default()
}

/// The modules of the deferred closures, or `Err` with the first external module that a record
/// of a closure evaluates before the first access. A closure is a deferred target and its static
/// dependencies. The link stage wraps these modules (`wrap_import_defer_closures`), and this walk
/// also follows only the static records. The records of an external module that evaluate it
/// early:
/// - `cjs` output: a module of a closure loads an external module at the position of the import,
///   in its init (`lazy_external_import_stmt`). A deferred import of an external module loads it
///   at the first access (`__deferNsCached`). But the output file of an entry module loads the
///   external modules of its `export *` chain when the file loads (`render_chunk_exports`:
///   `var ext = require("ext")` and a copy of the keys of `ext`). A module of a closure can be the
///   entry module of a file: with `preserveModules`, or as an entry point (user-defined, emitted,
///   or the target of an `import()` or `import.defer()` call). The check does not know the chunks,
///   so it also counts an entry module that gets an entry facade.
/// - `esm` output: an eager import or re-export of an external module in a module of a closure.
///   The chunk imports the external module at its start. This is safe if all entries already
///   start with that external (`initial_external_imports`). The output keeps a deferred import of
///   an external module (`import defer`, `import.defer()`). A `require()` call stays at its
///   position.
/// - `iife` and `umd` output: a static deferred import gets its external as a global or as a
///   wrapper argument. A dynamic external goes through the native loader, as in ESM output.
///
/// A builtin module and an external module with no side effects do not count: their early
/// evaluation is not observable. See internal-docs/import-defer/implementation.md ("External
/// modules").
fn deferred_closures(
  output: &NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
) -> Result<IndexBitSet<ModuleIdx>, ModuleIdx> {
  let modules = &output.module_table.modules;
  let runtime_idx = output.runtime.id();
  let format = options.format;
  let is_observable = |external: &ExternalModule| {
    external.side_effects.has_side_effects() && !is_node_like_builtin(external.id.as_str())
  };
  let initial = OnceCell::new();
  let evaluates_external_early = |rec: &ResolvedImportRecord, external: &ExternalModule| {
    if rec.kind != ImportKind::Import
      || matches!(format, OutputFormat::Cjs)
      || !is_observable(external)
    {
      return false;
    }
    if rec.is_defer_phase() {
      // An IIFE or UMD parameter cannot supply a deferred namespace.
      return !format.is_esm();
    }
    !initial.get_or_init(|| initial_external_imports(output)).contains(&external.idx)
  };
  let mut stack = vec![];
  // Adds the target of `rec` to the walk, or returns the external module that it evaluates early.
  let push = |stack: &mut Vec<ModuleIdx>, rec: &ResolvedImportRecord| {
    let Some(target) = rec.resolved_module else { return Ok(()) };
    match &modules[target] {
      Module::Normal(_) => stack.push(target),
      Module::External(external) if evaluates_external_early(rec, external) => {
        return Err(target);
      }
      Module::External(_) => {}
    }
    Ok(())
  };
  for module in modules.iter().filter_map(Module::as_normal) {
    for rec in module.import_records.iter().filter(|rec| rec.is_defer_phase()) {
      push(&mut stack, rec)?;
    }
  }
  let mut visited = IndexBitSet::new(modules.len());
  while let Some(idx) = stack.pop() {
    if idx == runtime_idx || !visited.set_bit(idx) {
      continue;
    }
    let Module::Normal(module) = &modules[idx] else { continue };
    for rec in module.import_records.iter().filter(|rec| rec.kind.is_static()) {
      push(&mut stack, rec)?;
    }
  }
  if matches!(format, OutputFormat::Cjs) {
    // The `export *` chains of the modules of the closures that can be entry modules.
    let mut stack = if options.preserve_modules {
      visited.index_of_one().collect::<Vec<_>>()
    } else {
      output
        .entry_points
        .iter()
        .map(|entry| entry.idx)
        .filter(|&idx| visited.has_bit(idx))
        .collect()
    };
    let mut star_visited = IndexBitSet::new(modules.len());
    while let Some(idx) = stack.pop() {
      if !star_visited.set_bit(idx) {
        continue;
      }
      let Module::Normal(module) = &modules[idx] else { continue };
      for rec in &module.import_records {
        if !rec.meta.contains(ImportRecordMeta::IsExportStar) {
          continue;
        }
        let Some(target) = rec.resolved_module else { continue };
        match &modules[target] {
          Module::Normal(_) => stack.push(target),
          Module::External(external) if is_observable(external) => return Err(target),
          Module::External(_) => {}
        }
      }
    }
  }
  Ok(visited)
}

/// Mark each static importer of the roots once. Both the async status
/// and the need for preparation propagate through ordinary imports.
fn static_ancestors(
  mut roots: Vec<ModuleIdx>,
  importers: &IndexVec<ModuleIdx, Vec<ModuleIdx>>,
) -> IndexBitSet<ModuleIdx> {
  let mut seen = IndexBitSet::new(importers.len());
  roots.retain(|&idx| seen.set_bit(idx));
  while let Some(idx) = roots.pop() {
    roots.extend(importers[idx].iter().copied().filter(|&parent| seen.set_bit(parent)));
  }
  seen
}

/// An eager sibling can run in an initializer when the static graph is
/// self-contained. A deferred edge already has its own preparation.
/// The ESM scheduler starts all private async dependencies in source
/// order, including siblings that release earlier waits. A shared async
/// consumer may need a native boundary for its synchronous ancestors.
/// See internal-docs/import-defer/implementation.md#top-level-await.
fn can_wrap_eager_sibling(
  importer: ModuleIdx,
  target: ModuleIdx,
  modules: &IndexModules,
  visited: &mut FxHashSet<ModuleIdx>,
  reaches_tla: &IndexBitSet<ModuleIdx>,
  closures: &IndexBitSet<ModuleIdx>,
  importers: &IndexVec<ModuleIdx, Vec<ModuleIdx>>,
) -> bool {
  let mut stack = vec![target];
  while let Some(idx) = stack.pop() {
    if !visited.insert(idx) {
      continue;
    }
    let Some(module) = modules[idx].as_normal() else { return false };
    if !matches!(
      module.module_type,
      ModuleType::Js | ModuleType::Jsx | ModuleType::Ts | ModuleType::Tsx
    ) || module.meta.has_lazy_export()
    {
      return false;
    }
    for rec in &module.import_records {
      if !rec.kind.is_static() {
        continue;
      }
      let Some(dep) = rec.resolved_module else { return false };
      if !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
        return false;
      }
      if rec.is_defer_phase() && closures.has_bit(dep) {
        continue;
      }
      if reaches_tla.has_bit(dep) {
        if rec.kind != ImportKind::Import || closures.has_bit(dep) {
          return false;
        }
        // The caller already accounts for one import of the sibling.
        // A second edge from its own dependency is a return to the same
        // evaluation. The eager scheduler handles this back edge.
        let back_edge =
          target != importer && dep == target && idx != importer && importers[dep].len() == 2;
        if importers[dep].len() != 1 && !back_edge {
          return false;
        }
      }
      stack.push(dep);
    }
  }
  true
}

/// Finds import lists where deferred preparation or an async wrapper changes when a sibling
/// starts. Uses the early top-level await flag of `mark_tla_before_tree_shaking`.
///
/// The preparation of the deferred import (`__esmGather`) waits for the modules with top-level
/// `await` in the body of the importer. A module outside the closures has no wrapper, so the code
/// of its imports runs before its body: the later import runs before the modules with top-level
/// `await` start. In native order, they start first. Async wrappers can also suspend before later
/// imports run, where native ESM would start the remaining siblings. In a build with
/// one chunk, an external module runs first also without the deferral, so it does not count. In a
/// build with more chunks, a chunk imports an external module in the order of its imports.
fn unsupported_async_import_order(
  output: &NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
  closures: &IndexBitSet<ModuleIdx>,
  concurrent: &mut Vec<ModuleIdx>,
  checked_siblings: &mut FxHashSet<ModuleIdx>,
) -> Option<UnsupportedReason> {
  let modules = &output.module_table.modules;
  let normal_modules = || modules.iter().filter_map(Module::as_normal);
  let multiple_chunks = can_have_more_chunks(output, options);
  let queue = normal_modules()
    .filter(|module| has_syntactic_tla(module))
    .map(|module| module.idx)
    .collect::<Vec<_>>();
  if queue.is_empty() {
    return None;
  }
  let mut eager_roots = queue.clone();
  let mut deferred = Vec::new();
  let mut importers = IndexVec::<ModuleIdx, Vec<ModuleIdx>>::from_vec(vec![vec![]; modules.len()]);
  for module in normal_modules() {
    for rec in &module.import_records {
      if matches!(rec.kind, ImportKind::Import)
        && let Some(dependency) = rec.resolved_module
      {
        importers[dependency].push(module.idx);
        if rec.is_defer_phase() {
          deferred.push((module.idx, dependency));
        }
      } else if matches!(rec.kind, ImportKind::DynamicImport | ImportKind::Require)
        && !rec.is_defer_phase()
        && let Some(target) = rec.resolved_module
      {
        eager_roots.push(target);
      }
    }
  }
  let reaches_tla = static_ancestors(queue, &importers);
  // An ordinary importer can suspend the chunk on a preparation in a
  // child, even when it has no deferred request of its own.
  let prepares = static_ancestors(
    deferred.into_iter().filter_map(|(idx, dep)| reaches_tla.has_bit(dep).then_some(idx)).collect(),
    &importers,
  );
  // Preparation starts modules with their own TLA and follows their eager imports. User
  // entries and ordinary dynamic imports can also start a closure without preparing it.
  // All other wrapped bodies run after preparation has finished their async dependencies.
  eager_roots
    .extend(output.entry_points.iter().filter(|e| e.kind.is_user_defined()).map(|e| e.idx));
  let mut eager = IndexBitSet::new(modules.len());
  while let Some(idx) = eager_roots.pop() {
    if reaches_tla.has_bit(idx) && eager.set_bit(idx) {
      eager_roots.extend(
        modules[idx]
          .import_records()
          .iter()
          .filter(|rec| rec.kind == ImportKind::Import && !rec.is_defer_phase())
          .filter_map(|rec| rec.resolved_module),
      );
    }
  }
  let mut import_cycles = None;
  normal_modules().find_map(|module| {
    let wrapped = closures.has_bit(module.idx);
    if !eager.has_bit(module.idx) {
      return None;
    }
    // A preserved entry can also reach the same hosts through only
    // eager requests. If all remaining initializers are in its body,
    // start them there before waiting for the first one.
    let body_inits = wrapped
      || (options.preserve_modules
        && module
          .import_records
          .iter()
          .filter(|rec| rec.kind == ImportKind::Import)
          .filter_map(|rec| rec.resolved_module)
          .skip_while(|&idx| !reaches_tla.has_bit(idx))
          .all(|idx| closures.has_bit(idx)));
    let mut needs_concurrent_start = false;
    let mut after_async_import = false;
    let mut consecutive_deferred = true;
    let mut after_async_deferred_import = false;
    let mut after_nested_preparation = false;
    let mut evaluation = None;
    let mut checked = 0;
    for (index, rec) in module.import_records.iter().enumerate() {
      let Some(target) = rec.resolved_module else { continue };
      if rec.kind != ImportKind::Import || target == output.runtime.id() {
        continue;
      }
      let is_async = reaches_tla.has_bit(target);
      if after_async_import || is_async {
        consecutive_deferred &= rec.is_defer_phase()
          && modules[target].as_normal().is_some_and(|m| m.exports_kind != ExportsKind::CommonJs);
      }
      // A later eager sibling can release the pending await (#12365).
      // A native request cannot join the generated startup walk, even
      // when the preparation happens in a child.
      if !rec.is_defer_phase() {
        if !wrapped && multiple_chunks && modules[target].is_external() {
          if after_async_deferred_import {
            return Some(UnsupportedReason::ImportAfterAsyncDeferredImport(module.idx));
          }
          if after_nested_preparation {
            return Some(UnsupportedReason::SerialAsyncImports(module.idx));
          }
        }
        needs_concurrent_start |= after_async_deferred_import && modules[target].is_normal();
      }
      // Native module loading starts siblings before waiting for their async evaluations.
      // A deferred preparation in the importer body cannot start while an earlier import
      // waits. An async wrapper likewise awaits an eager dependency before its next init.
      let later_init = if rec.is_defer_phase() {
        is_async
      } else {
        (body_inits || after_nested_preparation)
          && modules[target].side_effects().has_side_effects()
      };
      // A consecutive run of deferred ESM requests uses one gather,
      // including roots in separate hosts.
      if after_async_import && later_init && !consecutive_deferred {
        // Only expand the requests once we encounter a possible serial wait.
        let earlier_requests = evaluation.get_or_insert_with(EarlierRequests::default);
        for request in &module.import_records.as_raw_slice()[checked..index] {
          earlier_requests.visit(request, modules, module.idx, &reaches_tla);
        }
        let earlier_tlas = earlier_requests.tla.len();
        earlier_requests.visit(rec, modules, module.idx, &reaches_tla);
        checked = index + 1;
        if earlier_requests.needs_concurrent_start(
          earlier_tlas,
          modules,
          &importers,
          &reaches_tla,
          &mut import_cycles,
        ) {
          if !options.format.is_esm() || options.is_dev_mode_enabled() {
            return Some(UnsupportedReason::SerialAsyncImports(module.idx));
          }
          needs_concurrent_start = true;
        }
      }
      after_async_import |= is_async;
      after_async_deferred_import |= rec.is_defer_phase() && is_async;
      after_nested_preparation |= !rec.is_defer_phase() && prepares.has_bit(target);
    }
    if needs_concurrent_start {
      // If the first async request is eager, include it too. Leaving even
      // one request in this suffix at chunk load can start it out of order
      // or suspend the loader before a later request releases the wait.
      if !wrapped {
        let mut pending = false;
        let mut deferred = false;
        for rec in &module.import_records {
          let Some(target) = rec.resolved_module else { continue };
          if rec.kind != ImportKind::Import || target == output.runtime.id() {
            continue;
          }
          pending |= reaches_tla.has_bit(target);
          deferred |= rec.is_defer_phase() && reaches_tla.has_bit(target);
          if !pending
            || rec.is_defer_phase()
            || closures.has_bit(target)
            || (!multiple_chunks && modules[target].is_external())
          {
            continue;
          }
          if !options.format.is_esm()
            || options.is_dev_mode_enabled()
            || !can_wrap_eager_sibling(
              module.idx,
              target,
              modules,
              checked_siblings,
              &reaches_tla,
              closures,
              &importers,
            )
          {
            return Some(if deferred {
              UnsupportedReason::ImportAfterAsyncDeferredImport(module.idx)
            } else {
              UnsupportedReason::SerialAsyncImports(module.idx)
            });
          }
        }
      }
      concurrent.push(module.idx);
    }
    None
  })
}

/// An eager request evaluates its target. A deferred request only prepares it until it
/// reaches a module with its own top-level await, which evaluates its eager dependencies.
#[derive(Default)]
struct EarlierRequests {
  prepared: FxHashSet<ModuleIdx>,
  evaluated: FxHashSet<ModuleIdx>,
  stack: Vec<(ModuleIdx, bool)>,
  new_bodies: Vec<ModuleIdx>,
  tla: Vec<ModuleIdx>,
  checked_tla: usize,
  waits_for_all: FxHashSet<ModuleIdx>,
}

impl EarlierRequests {
  /// Record this request and the bodies it starts for the first time. Each module's
  /// imports are visited at most twice per importer, once in each phase.
  fn visit(
    &mut self,
    request: &ResolvedImportRecord,
    modules: &IndexModules,
    importer: ModuleIdx,
    reaches_tla: &IndexBitSet<ModuleIdx>,
  ) {
    self.new_bodies.clear();
    let Some(target) = request.resolved_module else { return };
    if request.kind != ImportKind::Import {
      return;
    }
    self.stack.push((target, request.is_defer_phase()));
    while let Some((idx, deferred)) = self.stack.pop() {
      // A path back through the importer cannot start its later requests.
      if idx == importer || self.evaluated.contains(&idx) {
        continue;
      }
      let own_tla = modules[idx].as_normal().is_some_and(has_syntactic_tla);
      let prepare_only = deferred && !own_tla;
      if prepare_only {
        if !reaches_tla.has_bit(idx) || !self.prepared.insert(idx) {
          continue;
        }
      } else {
        self.evaluated.insert(idx);
        self.new_bodies.push(idx);
        if own_tla {
          self.tla.push(idx);
        }
      }
      self.stack.extend(modules[idx].import_records().iter().filter_map(|rec| {
        if rec.kind != ImportKind::Import {
          return None;
        }
        Some((rec.resolved_module?, prepare_only || rec.is_defer_phase()))
      }));
    }
  }

  /// Both phases wait for top-level await in the static closure. A new body can be
  /// delayed if it must already wait for every earlier async module. Intersect their
  /// dependents, visiting each earlier async module's reverse closure once per importer.
  fn needs_concurrent_start(
    &mut self,
    earlier_tlas: usize,
    modules: &IndexModules,
    importers: &IndexVec<ModuleIdx, Vec<ModuleIdx>>,
    reaches_tla: &IndexBitSet<ModuleIdx>,
    import_cycles: &mut Option<FxHashSet<ModuleIdx>>,
  ) -> bool {
    if self.new_bodies.is_empty() {
      return false;
    }
    if earlier_tlas == 0 || self.new_bodies.iter().any(|&idx| !reaches_tla.has_bit(idx)) {
      return true;
    }
    // A back edge can bypass the wait for an evaluating ancestor.
    let cyclic = import_cycles.get_or_insert_with(|| {
      crate::utils::synchronous_cycle_modules(modules, |_, rec| rec.kind == ImportKind::Import)
    });
    while self.checked_tla < earlier_tlas {
      let mut stack = vec![self.tla[self.checked_tla]];
      let mut dependents = FxHashSet::default();
      while let Some(idx) = stack.pop() {
        if !cyclic.contains(&idx) && dependents.insert(idx) {
          stack.extend(&importers[idx]);
        }
      }
      if self.checked_tla == 0 {
        self.waits_for_all = dependents;
      } else {
        self.waits_for_all.retain(|idx| dependents.contains(idx));
      }
      self.checked_tla += 1;
      if self.new_bodies.iter().any(|idx| !self.waits_for_all.contains(idx)) {
        return true;
      }
    }
    self.new_bodies.iter().any(|idx| !self.waits_for_all.contains(idx))
  }
}

/// Whether the build can make more than one chunk. A build with one user-defined or emitted entry,
/// no `import()`, no `preserveModules` and no code splitting groups makes one chunk, and so does a
/// build with code splitting off.
fn can_have_more_chunks(
  output: &NormalizedScanStageOutput,
  options: &NormalizedBundlerOptions,
) -> bool {
  !options.code_splitting.is_disabled()
    && (options.preserve_modules
      || options.has_manual_code_splitting_groups()
      || output.entry_points.iter().filter(|entry| entry.kind.is_user_defined()).count() != 1
      || output
        .module_table
        .modules
        .iter()
        .filter_map(Module::as_normal)
        .any(|module| module.import_records.iter().any(|rec| rec.kind.is_dynamic())))
}

/// Writes the saved results of the deferral into the scan output.
fn keep_deferral(output: &mut NormalizedScanStageOutput) {
  for module in output.module_table.modules.iter_mut().filter_map(Module::as_normal_mut) {
    let Some(scan) = module.ecma_view.import_defer_scan.as_deref() else { continue };
    let stmt_infos = &mut output.stmt_infos[module.idx];
    let mut adds_side_effect = false;
    for &(stmt_idx, flags) in &scan.eval_flags {
      let eval_flags = &mut stmt_infos[stmt_idx].eval_flags;
      adds_side_effect |= flags.contains(StmtEvalFlags::UnknownSideEffect)
        && !eval_flags.contains(StmtEvalFlags::UnknownSideEffect);
      // The deferred analysis only adds side effects to the eager one, so the union keeps each
      // statement that one of them keeps.
      *eval_flags |= flags;
    }
    // `lazy_check_side_effects` computed the side effects of the module from the eager flags.
    if adds_side_effect
      && matches!(module.ecma_view.side_effects, DeterminedSideEffects::Analyzed(false))
    {
      module.ecma_view.side_effects = DeterminedSideEffects::Analyzed(true);
    }
  }
}

/// Lowers each deferred import to a normal import. The scan results of the modules are already
/// the results of an eager import, except the writes to a deferred namespace.
fn lower_deferred_imports(
  output: &mut NormalizedScanStageOutput,
  reason: &UnsupportedReason,
  options: &NormalizedBundlerOptions,
) -> Result<(), Vec<BuildDiagnostic>> {
  let check_async_chunks = matches!(
    reason,
    UnsupportedReason::SerialAsyncImports(_) | UnsupportedReason::ImportAfterAsyncDeferredImport(_)
  ) && matches!(options.format, OutputFormat::Esm)
    && !options.code_splitting.is_disabled()
    && !options.preserve_modules
    // Strict wrappers evaluate their requests themselves, even across chunk boundaries.
    && !options.is_strict_execution_order_enabled()
    && options.file.is_none();
  let (static_message, dynamic_message) = reason.messages(&output.module_table.modules);
  let mut warnings = vec![];
  let mut errors = vec![];
  for module in output.module_table.modules.iter_mut().filter_map(Module::as_normal_mut) {
    let mut has_static_defer = false;
    for rec in module.ecma_view.import_records.iter_mut().filter(|rec| rec.is_defer_phase()) {
      has_static_defer |= rec.kind == ImportKind::Import;
      rec.meta.remove(ImportRecordMeta::DeferPhase);
      let message =
        if rec.kind == ImportKind::DynamicImport { &dynamic_message } else { &static_message };
      let span = rec.state.importer_span;
      warnings.push(
        BuildDiagnostic::oxc_error(
          module.ecma_view.source.clone(),
          module.id.as_str().to_string(),
          String::new(),
          message.clone(),
          vec![LabeledSpan::at(span.start..span.end, "The deferred phase is removed here.")],
          EventKind::UnsupportedFeatureError,
        )
        .with_severity_warning(),
      );
    }
    if check_async_chunks
      && (has_static_defer
        || matches!(reason, UnsupportedReason::SerialAsyncImports(idx) if *idx == module.idx))
    {
      // The importer of a nested preparation can have only eager
      // requests of its own. Its siblings need loader boundaries too.
      output.async_fallback_importers.push(module.idx);
    }
    if let Some(scan) = module.ecma_view.import_defer_scan.take() {
      // With an eager import, the scanner reports these errors.
      errors.extend(scan.namespace_writes.into_iter().map(|write| {
        BuildDiagnostic::assign_to_import(
          module.id.as_arc_str().clone(),
          module.ecma_view.source.clone(),
          write.span,
          write.name,
          Some(write.import_decl_span),
          Some(write.imported_name),
        )
      }));
    }
  }
  if !errors.is_empty() {
    return Err(errors);
  }
  output.warnings.extend(warnings);
  Ok(())
}
