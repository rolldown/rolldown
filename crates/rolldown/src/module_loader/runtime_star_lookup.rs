//! Finds the lazy barrels whose namespace object the linker will read to look up an imported name
//! at runtime, such as `import { sep }` through `export * from 'node:path'`.
//!
//! Tree shaking keeps the whole body of a module whose namespace object is used, so no import
//! record of such a barrel can stay deferred. See `compute_body_demand_keys`.
//!
//! This follows each demanded name from the entries to the module that exports it. The names that
//! the loader requested do not work here: they include names that it only searched for in several
//! `export *` targets, and names whose import an edit removed.
//!
//! The answers must match `LinkStage::bind_imports_and_exports`. If this misses a lookup, the build
//! fails with `LAZY_BARREL_UNLOADED_BINDING`. If it reports one too many, modules load needlessly.

use oxc_index::IndexVec;
use oxc_str::CompactStr;
use rolldown_common::{
  EcmaModuleAstUsage, ExportOrigin, ExportsKind, HybridIndexVec, ImportKind, ImportRecordIdx,
  ImportRecordMeta, ImporterRecord, Module, ModuleIdx, NamedImport, NormalModule, Specifier,
  StmtInfos, SymbolRef,
};
use rustc_hash::{FxHashMap, FxHashSet};

/// The module graph in the middle of a scan.
pub(super) struct ScannedGraph<'a> {
  /// Modules that this scan loaded. They replace the ones of the last build.
  pub modules: &'a HybridIndexVec<ModuleIdx, Option<Module>>,
  pub stmt_infos: &'a HybridIndexVec<ModuleIdx, Option<StmtInfos>>,
  /// Modules of the last build, in a partial scan.
  pub last_modules: Option<&'a IndexVec<ModuleIdx, Module>>,
  pub last_stmt_infos: Option<&'a IndexVec<ModuleIdx, StmtInfos>>,
  /// Records of `last_modules` that this scan resolved.
  pub resolved_records: FxHashMap<(ModuleIdx, ImportRecordIdx), ModuleIdx>,
  pub importers: &'a IndexVec<ModuleIdx, Vec<ImporterRecord>>,
  pub code_splitting_disabled: bool,
}

#[derive(Default)]
struct Demand<'a> {
  names: FxHashSet<&'a CompactStr>,
  body: bool,
  all: bool,
}

enum Request<'a> {
  Name(&'a CompactStr),
  All,
}

/// What `export *` adds to the exports of a module.
#[derive(Default)]
struct StarExports<'a> {
  /// The module that provides each name, or `None` if the name is read at runtime because a
  /// CommonJS module exports it.
  providers: FxHashMap<&'a CompactStr, Option<ModuleIdx>>,
  /// Whether there can be more names, known only at runtime.
  is_dynamic: bool,
}

impl<'a> ScannedGraph<'a> {
  /// Returns the modules of `barrels` that need a runtime lookup, in index order.
  pub(super) fn barrels_with_runtime_lookup(
    &self,
    barrels: &FxHashSet<ModuleIdx>,
    entries: impl Iterator<Item = ModuleIdx>,
  ) -> Vec<ModuleIdx> {
    // Most barrels export only static names, so rule them out before the walk over all demand.
    if !self.reaches_dynamic_exports(barrels) {
      return vec![];
    }
    let mut found = vec![];
    let mut demands: FxHashMap<ModuleIdx, Demand<'a>> = FxHashMap::default();
    let mut star_exports: FxHashMap<ModuleIdx, StarExports<'a>> = FxHashMap::default();
    let mut queue = entries.map(|idx| (idx, Request::All)).collect::<Vec<_>>();
    while let Some((idx, request)) = queue.pop() {
      let Some(module) = self.normal_module(idx) else { continue };
      let demand = demands.entry(idx).or_default();
      if demand.all {
        continue;
      }
      let is_first = demand.names.is_empty();
      let request = if module.can_defer_body() { request } else { Request::All };
      let Request::Name(name) = request else {
        demand.all = true;
        self.demand_all(module, &mut queue);
        continue;
      };
      if !demand.names.insert(name) {
        continue;
      }
      if is_first {
        self.demand_modules_with_side_effects(module, &mut queue);
      }
      if let Some(export) = module.named_exports.get(name) {
        match module.classify_export(export) {
          ExportOrigin::ReExport(import) => self.demand_import(module, import, &mut queue),
          ExportOrigin::Own if !demand.body => {
            demand.body = true;
            self.demand_body(module, &mut queue);
          }
          ExportOrigin::Own => {}
        }
        continue;
      }
      let star_exports = star_exports.entry(idx).or_insert_with(|| self.star_exports(module));
      match star_exports.providers.get(name) {
        Some(Some(provider)) => queue.push((*provider, Request::Name(name))),
        None if !star_exports.is_dynamic => {}
        Some(None) | None => {
          if barrels.contains(&idx) {
            found.push(idx);
          }
          queue.push((idx, Request::All));
        }
      }
    }
    found.sort_unstable();
    found.dedup();
    found
  }

  fn demand_import(
    &self,
    module: &'a NormalModule,
    import: &'a NamedImport,
    queue: &mut Vec<(ModuleIdx, Request<'a>)>,
  ) {
    if let Some(importee) = self.resolved(module, import.record_idx) {
      queue.push((
        importee,
        match &import.imported {
          Specifier::Star => Request::All,
          Specifier::Literal(name) => Request::Name(name),
        },
      ));
    }
  }

  fn demand_all(&self, module: &'a NormalModule, queue: &mut Vec<(ModuleIdx, Request<'a>)>) {
    self.demand_modules_with_side_effects(module, queue);
    self.demand_body(module, queue);
    for (rec_idx, rec) in module.import_records.iter_enumerated() {
      if rec.meta.contains(ImportRecordMeta::IsExportStar)
        && let Some(importee) = self.resolved(module, rec_idx)
      {
        queue.push((importee, Request::All));
      }
    }
    for import in module.named_imports.values() {
      if module.import_records[import.record_idx].meta.contains(ImportRecordMeta::IsReExportOnly) {
        self.demand_import(module, import, queue);
      }
    }
  }

  /// Demands what the statements of `module` use. Its `export ... from` declarations do not count.
  fn demand_body(&self, module: &'a NormalModule, queue: &mut Vec<(ModuleIdx, Request<'a>)>) {
    for (rec_idx, rec) in module.import_records.iter_enumerated() {
      if rec.kind != ImportKind::Import
        && let Some(importee) = self.resolved(module, rec_idx)
      {
        queue.push((importee, Request::All));
      }
    }
    if module.named_imports.is_empty() {
      return;
    }
    let used = self.used_imports(module);
    for (symbol_ref, import) in &module.named_imports {
      let is_reexport =
        module.import_records[import.record_idx].meta.contains(ImportRecordMeta::IsReExportOnly);
      if !is_reexport && used.as_ref().is_none_or(|used| used.contains(symbol_ref)) {
        self.demand_import(module, import, queue);
      }
    }
  }

  /// Modules with side effects run when `module` is used, also if no name of theirs is.
  fn demand_modules_with_side_effects(
    &self,
    module: &'a NormalModule,
    queue: &mut Vec<(ModuleIdx, Request<'a>)>,
  ) {
    queue.extend(
      module
        .import_records
        .indices()
        .filter_map(|rec_idx| self.resolved(module, rec_idx))
        .filter(|&idx| self.normal_module(idx).is_some_and(|importee| !importee.can_defer_body()))
        .map(|idx| (idx, Request::All)),
    );
  }

  /// The imports that a statement or an export of `module` reads, or `None` if any can be read.
  fn used_imports(&self, module: &NormalModule) -> Option<FxHashSet<SymbolRef>> {
    if module.meta.has_eval() {
      return None;
    }
    let stmt_infos = self
      .stmt_infos
      .try_get(module.idx)
      .and_then(Option::as_ref)
      .or_else(|| self.last_stmt_infos.and_then(|infos| infos.get(module.idx)))?;
    Some(
      stmt_infos
        .iter()
        .flat_map(|stmt_info| &stmt_info.referenced_symbols)
        .map(|reference| *reference.symbol_ref())
        .chain(module.named_exports.values().map(|export| export.referenced))
        .collect(),
    )
  }

  /// See `LinkStage::add_exports_for_export_star`, where the first export of a name wins too.
  fn star_exports(&self, root: &'a NormalModule) -> StarExports<'a> {
    let mut star_exports = StarExports::default();
    let mut visited = FxHashSet::from_iter([root.idx]);
    let mut stack = self.star_targets(root);
    stack.reverse();
    while let Some(idx) = stack.pop() {
      if !visited.insert(idx) {
        continue;
      }
      let Some(module) = self.module(idx) else { continue };
      let Module::Normal(module) = module else {
        star_exports.is_dynamic = true;
        continue;
      };
      star_exports.is_dynamic |= self.is_commonjs(module);
      for (name, export) in &module.named_exports {
        // `export *` forwards `default` only from CommonJS.
        if name != "default" || export.came_from_commonjs {
          star_exports
            .providers
            .entry(name)
            .or_insert_with(|| (!export.came_from_commonjs).then_some(idx));
        }
      }
      let start = stack.len();
      stack.extend(self.star_targets(module));
      // Reversed so they are taken in source order.
      stack[start..].reverse();
    }
    star_exports
  }

  /// Whether `export *` of any of `barrels` reaches a module with names known only at runtime. See
  /// `determine_has_dynamic_exports`.
  fn reaches_dynamic_exports(&self, barrels: &FxHashSet<ModuleIdx>) -> bool {
    let mut visited = FxHashSet::default();
    let mut stack = barrels.iter().copied().collect::<Vec<_>>();
    while let Some(idx) = stack.pop() {
      if !visited.insert(idx) {
        continue;
      }
      match self.module(idx) {
        Some(Module::Normal(module)) if !self.is_commonjs(module) => {
          stack.extend(self.star_targets(module));
        }
        Some(_) => return true,
        None => {}
      }
    }
    false
  }

  /// The modules whose exports `module` forwards, in the order in which the linker visits them.
  fn star_targets(&self, module: &NormalModule) -> Vec<ModuleIdx> {
    let star_records = module
      .import_records
      .iter_enumerated()
      .filter(|(_, rec)| rec.meta.contains(ImportRecordMeta::IsExportStar))
      .map(|(rec_idx, _)| rec_idx);
    let cjs_reexport_records = module
      .ast_usage
      .contains(EcmaModuleAstUsage::IsCjsReexport)
      .then_some(&module.ecma_view.cjs_reexport_import_record_ids)
      .into_iter()
      .flatten()
      .copied();
    star_records
      .chain(cjs_reexport_records)
      .filter_map(|rec_idx| self.resolved(module, rec_idx))
      .collect()
  }

  /// The linker makes a module without module syntax CommonJS when something requires it. See
  /// `LinkStage::determine_module_exports_kind`.
  fn is_commonjs(&self, module: &NormalModule) -> bool {
    match module.exports_kind {
      ExportsKind::CommonJs => true,
      ExportsKind::Esm => false,
      ExportsKind::None => self.importers[module.idx].iter().any(|importer| match importer.kind {
        ImportKind::Require => true,
        ImportKind::DynamicImport => {
          self.code_splitting_disabled && !module.is_default_only_json_module()
        }
        _ => false,
      }),
    }
  }

  fn resolved(&self, module: &NormalModule, rec_idx: ImportRecordIdx) -> Option<ModuleIdx> {
    module.import_records[rec_idx]
      .resolved_module
      .or_else(|| self.resolved_records.get(&(module.idx, rec_idx)).copied())
  }

  fn normal_module(&self, idx: ModuleIdx) -> Option<&'a NormalModule> {
    self.module(idx).and_then(Module::as_normal)
  }

  fn module(&self, idx: ModuleIdx) -> Option<&'a Module> {
    self
      .modules
      .try_get(idx)
      .and_then(Option::as_ref)
      .or_else(|| self.last_modules.and_then(|modules| modules.get(idx)))
  }
}
