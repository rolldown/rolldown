use rolldown_common::{ImportKind, IndexModules, ModuleIdx, ResolvedImportRecord};
use rustc_hash::FxHashSet;

/// An eager cycle through another module can execute an importer before its dependencies load.
pub fn eager_import_cycle_modules(modules: &IndexModules) -> FxHashSet<ModuleIdx> {
  synchronous_cycle_modules(modules, |importer, rec| {
    !rec.is_defer_phase() && rec.resolved_module != Some(importer)
  })
}

pub fn synchronous_cycle_modules(
  modules: &IndexModules,
  include_record: impl Fn(ModuleIdx, &ResolvedImportRecord) -> bool,
) -> FxHashSet<ModuleIdx> {
  synchronous_cycles(modules, include_record).flatten().collect()
}

pub fn synchronous_cycles(
  modules: &IndexModules,
  include_record: impl Fn(ModuleIdx, &ResolvedImportRecord) -> bool,
) -> impl Iterator<Item = Vec<ModuleIdx>> {
  let mut graph = petgraph::prelude::DiGraphMap::<ModuleIdx, ()>::new();
  for module in modules.iter().filter_map(|module| module.as_normal()) {
    graph.add_node(module.idx);
    for rec in &module.import_records {
      if matches!(rec.kind, ImportKind::Import | ImportKind::Require)
        && include_record(module.idx, rec)
        && let Some(importee_idx) = rec.resolved_module
        && modules[importee_idx].is_normal()
      {
        graph.add_edge(module.idx, importee_idx, ());
      }
    }
  }

  // Use iterative DFS even for deeply nested module graphs.
  petgraph::algo::kosaraju_scc(&graph)
    .into_iter()
    .filter(move |component| component.len() > 1 || graph.contains_edge(component[0], component[0]))
}
