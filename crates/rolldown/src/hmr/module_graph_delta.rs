use json_escape_simd::escape;
use rolldown_common::{
  HmrStampTable, ImportKind, ImportRecordIdx, ImportRecordMeta, Module, ModuleIdx, ModuleTable,
  NormalModule, RUNTIME_MODULE_KEY, Specifier, lazy_proxy_target,
};
use rustc_hash::{FxHashMap, FxHashSet};

/// Stands for every export: `import * as ns`, `export * from`, `require()`, non-JS records.
const ANY_BINDING: &str = "*";

/// The export names `module` reads through each static import record, keyed by the record.
/// `"*"` for a whole-namespace read, an empty list for a side-effect-only import.
pub fn static_import_bindings(module: &NormalModule) -> FxHashMap<ImportRecordIdx, Vec<&str>> {
  let mut names_by_record: FxHashMap<ImportRecordIdx, Vec<&str>> = FxHashMap::default();
  for (record_idx, record) in module.import_records.iter_enumerated() {
    if !record.kind.is_static() {
      continue;
    }
    let names = names_by_record.entry(record_idx).or_default();
    if record.kind != ImportKind::Import || record.meta.contains(ImportRecordMeta::IsExportStar) {
      names.push(ANY_BINDING);
    }
  }
  for named_import in module.named_imports.values() {
    let Some(names) = names_by_record.get_mut(&named_import.record_idx) else { continue };
    let name = match &named_import.imported {
      Specifier::Star => ANY_BINDING,
      Specifier::Literal(name) => name.as_str(),
    };
    if !names.contains(&name) {
      names.push(name);
    }
  }
  names_by_record
}

/// `bindings[i]` for one module: per static edge in `out_edges`, the names read through it
/// when the target calls `import.meta.hot.acceptExports`, else `None`.
fn edge_bindings<'a>(
  module_table: &ModuleTable,
  module: &'a NormalModule,
  out_edges: &[usize],
  id_to_index: &FxHashMap<&str, usize>,
) -> Vec<Option<Vec<&'a str>>> {
  let names_by_record = static_import_bindings(module);
  let mut out_bindings: Vec<Option<Vec<&str>>> = vec![None; out_edges.len()];
  for (record_idx, record) in module.import_records.iter_enumerated() {
    if !record.kind.is_static() {
      continue;
    }
    let Some(target_idx) = record.resolved_module else { continue };
    let Module::Normal(target) = &module_table.modules[target_idx] else { continue };
    if !target.is_hmr_partially_accepting_module() {
      continue;
    }
    let Some(target_pos) = id_to_index.get(target.stable_id.as_str()) else { continue };
    let Some(edge_pos) = out_edges.iter().position(|pos| pos == target_pos) else { continue };
    let names = out_bindings[edge_pos].get_or_insert_with(Vec::new);
    for name in names_by_record.get(&record_idx).into_iter().flatten() {
      if !names.contains(name) {
        names.push(name);
      }
    }
  }
  out_bindings
}

/// Renders the compiler-emitted `__rolldown_runtime__.registerGraph(...)` prelude for a
/// payload carrying `carried_modules` — module-graph topology (static + dynamic edges).
///
/// The edge sets mirror the split `EcmaView::rebuild_importer_sets` maintains server-side:
/// `ImportKind::is_static()` records go to `edges`, `ImportKind::is_dynamic()` (`import()`)
/// records go to `dynamicEdges` — both resolving to normal modules. `HotAccept` and other
/// non-static/non-dynamic records contribute no edge, and the runtime module appears
/// nowhere (parity with its skipped HMR registration header).
///
/// `bindings[i][j]` lists the export names `ids[i]` imports through static edge `edges[i][j]`
/// (re-exports included), `"*"` for anything that reads the whole namespace, and an empty
/// list for a side-effect-only import. It is only filled for edges into a module that calls
/// `import.meta.hot.acceptExports`; other entries are `null`. `bindings` is an object keyed
/// by row, holding only rows with such an edge, and the key is left out when no row has
/// one. The runtime reads a missing row or entry as `"*"`.
///
/// `dynamicEdges` has the same sparse shape: an object keyed by row, holding only rows with
/// at least one `import()` edge, and left out when no row has one. A missing row means no
/// dynamic edges. `edges` stays a dense array: most modules import something, and an empty
/// row (`[]`) is shorter than a row key.
///
/// `stamps` (patches and lazy chunks only) is sparse like `dynamicEdges`; a missing row means
/// stamp 0.
///
/// `entries` lists the rows whose module is in `entry_modules`, and is left out when no row
/// is one.
///
/// A lazy proxy gets no row, and an `import()` edge into a proxy points at the module the
/// proxy stands for. Nothing runs under a proxy id in the client (`requestLazy` runs the real
/// module), so a proxy row would leave the real module with no importer that ran, and the
/// client boundary walk would stop there. See internal-docs/lazy-compilation/implementation.md.
///
/// `ids[0, local_count)` are the carried modules in input order; `ids[local_count, ..)` are
/// foreign edge targets interned on first use. Ids are interned by stable id, not by
/// `ModuleIdx`: the module behind an unfetched proxy is not in `module_table` yet. Returns
/// `None` when the payload carries no rows.
pub fn render_register_graph_source(
  module_table: &ModuleTable,
  carried_modules: impl IntoIterator<Item = ModuleIdx>,
  entry_modules: &FxHashSet<ModuleIdx>,
  stamp_table: Option<&HmrStampTable>,
) -> Option<String> {
  let data = register_graph_data(module_table, carried_modules)?;
  Some(render_graph_data(entry_modules, stamp_table, data))
}

struct RegisterGraphData<'a> {
  ids: Vec<&'a str>,
  local_modules: Vec<ModuleIdx>,
  local_count: usize,
  edges: Vec<Vec<usize>>,
  bindings: Vec<(usize, Vec<Option<Vec<&'a str>>>)>,
  dynamic_edges: Vec<(usize, Vec<usize>)>,
}

/// One topology collector serves string payloads and complete-program AST generation.
fn register_graph_data(
  module_table: &ModuleTable,
  carried_modules: impl IntoIterator<Item = ModuleIdx>,
) -> Option<RegisterGraphData<'_>> {
  let mut ids: Vec<&str> = Vec::new();
  let mut id_to_index: FxHashMap<&str, usize> = FxHashMap::default();
  // `local_modules[i]` is the module of row `i`.
  let mut local_modules: Vec<ModuleIdx> = Vec::new();

  for idx in carried_modules {
    let Module::Normal(module) = &module_table.modules[idx] else { continue };
    let stable_id = module.stable_id.as_str();
    if module.id.as_str() == RUNTIME_MODULE_KEY || lazy_proxy_target(stable_id).is_some() {
      continue;
    }
    id_to_index.entry(stable_id).or_insert_with(|| {
      ids.push(stable_id);
      local_modules.push(idx);
      ids.len() - 1
    });
  }
  let local_count = ids.len();
  if local_count == 0 {
    return None;
  }

  let mut edges: Vec<Vec<usize>> = Vec::with_capacity(local_count);
  // Sparse `(row, bindings)`: few modules import a module that calls `acceptExports`, and a
  // chunk's prelude lists all of its modules, so rows without such an edge are not emitted.
  let mut bindings: Vec<(usize, Vec<Option<Vec<&str>>>)> = Vec::new();
  // Sparse `(row, dynamic edges)` for the same reason: few modules call `import()`.
  let mut dynamic_edges: Vec<(usize, Vec<usize>)> = Vec::new();
  // Reused across modules: dedup import records targeting the same module without a
  // linear rescan of the edge list per record (quadratic for high-fan-out modules).
  let mut seen_static = FxHashSet::default();
  let mut seen_dynamic = FxHashSet::default();
  for (i, &module_idx) in local_modules.iter().enumerate() {
    let Module::Normal(module) = &module_table.modules[module_idx] else {
      unreachable!("carried rows are filtered to normal modules above");
    };
    seen_static.clear();
    seen_dynamic.clear();
    let mut needs_bindings = false;
    let mut out_edges = Vec::new();
    let mut dyn_out_edges = Vec::new();
    for record in &module.import_records {
      // Static edges and dynamic `import()` edges both ship; the runtime keeps them in
      // separate reverse indexes but unions them in `getImporters`. `HotAccept` records
      // are not import edges and are skipped.
      if !record.kind.is_static() && !record.kind.is_dynamic() {
        continue;
      }
      let Some(target_idx) = record.resolved_module else { continue };
      let Module::Normal(target) = &module_table.modules[target_idx] else { continue };
      if target.id.as_str() == RUNTIME_MODULE_KEY {
        continue;
      }
      let target_id = target.stable_id.as_str();
      let target_id = lazy_proxy_target(target_id).unwrap_or(target_id);
      let target_pos = *id_to_index.entry(target_id).or_insert_with(|| {
        ids.push(target_id);
        ids.len() - 1
      });
      if record.kind.is_static() {
        if seen_static.insert(target_pos) {
          out_edges.push(target_pos);
        }
        needs_bindings |= target.is_hmr_partially_accepting_module();
      } else if seen_dynamic.insert(target_pos) {
        dyn_out_edges.push(target_pos);
      }
    }
    if needs_bindings {
      bindings.push((i, edge_bindings(module_table, module, &out_edges, &id_to_index)));
    }
    edges.push(out_edges);
    if !dyn_out_edges.is_empty() {
      dynamic_edges.push((i, dyn_out_edges));
    }
  }

  Some(RegisterGraphData { ids, local_modules, local_count, edges, bindings, dynamic_edges })
}

/// Emit the same graph payload directly into the complete program. All nodes belong to the
/// generated source region; graph metadata must never acquire a user-module source mapping.
pub fn register_graph_ast<'a>(
  module_table: &ModuleTable,
  carried_modules: impl IntoIterator<Item = ModuleIdx>,
  entry_modules: &FxHashSet<ModuleIdx>,
  allocator: &'a oxc::allocator::Allocator,
  span: oxc::span::Span,
) -> Option<oxc::ast::ast::Statement<'a>> {
  use oxc::{
    allocator::Vec as ArenaVec,
    ast::{
      ast::{
        Argument, ArrayExpressionElement, Expression, IdentifierName, ObjectPropertyKind,
        PropertyKey, Statement, Str,
      },
      builder::AstBuilder,
    },
  };
  fn array<'a>(
    values: impl IntoIterator<Item = Expression<'a>>,
    span: oxc::span::Span,
    builder: &AstBuilder<'a>,
  ) -> Expression<'a> {
    Expression::new_array_expression(
      span,
      ArenaVec::from_iter_in(values.into_iter().map(ArrayExpressionElement::from), builder),
      builder,
    )
  }
  fn property<'a>(
    name: &str,
    value: Expression<'a>,
    span: oxc::span::Span,
    builder: &AstBuilder<'a>,
  ) -> ObjectPropertyKind<'a> {
    ObjectPropertyKind::new_object_property(
      span,
      PropertyKey::new_static_string_literal(span, Str::from_str_in(name, builder), None, builder),
      value,
      false,
      builder,
    )
  }
  let RegisterGraphData { ids, local_modules, local_count, edges, bindings, dynamic_edges } =
    register_graph_data(module_table, carried_modules)?;
  let builder = AstBuilder::new(allocator);
  let string = |value: &str| {
    Expression::new_string_literal(span, Str::from_str_in(value, &builder), None, &builder)
  };
  let number = |value: usize| {
    Expression::new_numeric_literal(
      span,
      f64::from(u32::try_from(value).expect("graph row fits u32")),
      None,
      &builder,
    )
  };
  let mut properties = ArenaVec::new_in(&builder);
  properties.push(property(
    "ids",
    array(ids.iter().map(|id| string(id)), span, &builder),
    span,
    &builder,
  ));
  properties.push(property("localCount", number(local_count), span, &builder));
  properties.push(property(
    "edges",
    array(
      edges.iter().map(|row| array(row.iter().map(|pos| number(*pos)), span, &builder)),
      span,
      &builder,
    ),
    span,
    &builder,
  ));
  if !bindings.is_empty() {
    let rows = ArenaVec::from_iter_in(
      bindings.iter().map(|(row, bindings)| {
        let len = bindings.iter().rposition(Option::is_some).map_or(0, |pos| pos + 1);
        let values = bindings[..len].iter().map(|names| match names {
          None => Expression::new_null_literal(span, &builder),
          Some(names) => array(names.iter().map(|name| string(name)), span, &builder),
        });
        property(itoa::Buffer::new().format(*row), array(values, span, &builder), span, &builder)
      }),
      &builder,
    );
    properties.push(property(
      "bindings",
      Expression::new_object_expression(span, rows, &builder),
      span,
      &builder,
    ));
  }
  if !dynamic_edges.is_empty() {
    let rows = ArenaVec::from_iter_in(
      dynamic_edges.iter().map(|(row, edges)| {
        property(
          itoa::Buffer::new().format(*row),
          array(edges.iter().map(|pos| number(*pos)), span, &builder),
          span,
          &builder,
        )
      }),
      &builder,
    );
    properties.push(property(
      "dynamicEdges",
      Expression::new_object_expression(span, rows, &builder),
      span,
      &builder,
    ));
  }
  let mut entries = local_modules
    .iter()
    .enumerate()
    .filter_map(|(row, idx)| entry_modules.contains(idx).then_some(row))
    .peekable();
  if entries.peek().is_some() {
    properties.push(property(
      "entries",
      array(entries.map(number), span, &builder),
      span,
      &builder,
    ));
  }
  let callee = Expression::new_static_member_expression(
    span,
    Expression::new_identifier(span, "__rolldown_runtime__", &builder),
    IdentifierName::new(span, "registerGraph", &builder),
    false,
    &builder,
  );
  Some(Statement::new_expression_statement(
    span,
    Expression::new_call_expression(
      span,
      callee,
      None,
      [Argument::from(Expression::new_object_expression(span, properties, &builder))],
      false,
      &builder,
    ),
    &builder,
  ))
}

fn render_graph_data(
  entry_modules: &FxHashSet<ModuleIdx>,
  stamp_table: Option<&HmrStampTable>,
  data: RegisterGraphData<'_>,
) -> String {
  let RegisterGraphData { ids, local_modules, local_count, edges, bindings, dynamic_edges } = data;
  let mut source = String::with_capacity(ids.len() * 32);
  source.push_str("__rolldown_runtime__.registerGraph({ids:[");
  for (i, id) in ids.iter().enumerate() {
    if i > 0 {
      source.push(',');
    }
    source.push_str(&escape(id));
  }
  source.push_str("],localCount:");
  source.push_str(itoa::Buffer::new().format(local_count));
  source.push_str(",edges:[");
  for (i, out_edges) in edges.iter().enumerate() {
    if i > 0 {
      source.push(',');
    }
    source.push('[');
    for (j, target_pos) in out_edges.iter().enumerate() {
      if j > 0 {
        source.push(',');
      }
      source.push_str(itoa::Buffer::new().format(*target_pos));
    }
    source.push(']');
  }
  source.push(']');
  if !bindings.is_empty() {
    source.push_str(",bindings:{");
    for (n, (row, out_bindings)) in bindings.iter().enumerate() {
      if n > 0 {
        source.push(',');
      }
      source.push_str(itoa::Buffer::new().format(*row));
      source.push_str(":[");
      // trailing `null`s are dropped: a missing entry reads the same as `null`
      let len = out_bindings.iter().rposition(Option::is_some).map_or(0, |pos| pos + 1);
      for (j, names) in out_bindings[..len].iter().enumerate() {
        if j > 0 {
          source.push(',');
        }
        match names {
          None => source.push_str("null"),
          Some(names) => {
            source.push('[');
            for (k, name) in names.iter().enumerate() {
              if k > 0 {
                source.push(',');
              }
              source.push_str(&escape(name));
            }
            source.push(']');
          }
        }
      }
      source.push(']');
    }
    source.push('}');
  }
  if !dynamic_edges.is_empty() {
    source.push_str(",dynamicEdges:{");
    for (n, (row, out_edges)) in dynamic_edges.iter().enumerate() {
      if n > 0 {
        source.push(',');
      }
      source.push_str(itoa::Buffer::new().format(*row));
      source.push_str(":[");
      for (j, target_pos) in out_edges.iter().enumerate() {
        if j > 0 {
          source.push(',');
        }
        source.push_str(itoa::Buffer::new().format(*target_pos));
      }
      source.push(']');
    }
    source.push('}');
  }
  if let Some(stamp_table) = stamp_table {
    source.push_str(",stamps:{");
    let mut first = true;
    for (row, id) in ids[..local_count].iter().enumerate() {
      let stamp = stamp_table.render_time_stamp(id);
      if stamp == 0 {
        continue;
      }
      if !first {
        source.push(',');
      }
      first = false;
      source.push_str(itoa::Buffer::new().format(row));
      source.push(':');
      source.push_str(itoa::Buffer::new().format(stamp));
    }
    source.push('}');
  }
  let mut entry_rows =
    local_modules.iter().enumerate().filter(|(_, idx)| entry_modules.contains(idx));
  if let Some((first_row, _)) = entry_rows.next() {
    source.push_str(",entries:[");
    source.push_str(itoa::Buffer::new().format(first_row));
    for (row, _) in entry_rows {
      source.push(',');
      source.push_str(itoa::Buffer::new().format(row));
    }
    source.push(']');
  }
  source.push_str("});");

  tracing::debug!(
    target: "hmr",
    "registerGraph manifest: {} bytes, {} carried modules, {} interned ids",
    source.len(),
    local_count,
    ids.len(),
  );

  source
}
