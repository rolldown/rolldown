//! Runtime placement is the last change to the physical chunk graph, before naming. Keep the
//! order of user modules and only redirect or remove edges to the standalone runtime.
//! See internal-docs/code-splitting/implementation.md#runtime-module-placement.

use itertools::Itertools;
use oxc::{
  ast::ast::{Declaration, Expression, Statement, VariableDeclarationKind},
  span::GetSpan,
};
use oxc_str::CompactStr;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkReasonType, LocalRuntimeHelper, ModuleIdx, OutputFormat,
  PathsOutputOption, PostChunkOptimizationOperation, PreserveEntrySignatures, StaticImport,
  StmtInfoIdx, WrapKind,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::chunk_graph::{ChunkGraph, InlineRuntimeFactory};

use super::{GenerateStage, dynamic_entry_namespace::is_pure_dynamic_entry_chunk};

/// The source size of the duplicate helpers that a build accepts to remove one file.
const MAX_COPIED_HELPER_BYTES: usize = 1200;

#[derive(Clone)]
struct HoistedHelper {
  stmt: StmtInfoIdx,
  state: bool,
  helper: LocalRuntimeHelper,
}

/// What remains to evaluate at the start of a split build.
enum RuntimeStart {
  Helpers,
  BareBuiltin(ModuleIdx),
  Observable,
}

impl GenerateStage<'_> {
  pub(super) fn place_runtime_module(&mut self, graph: &mut ChunkGraph) {
    if self.options.code_splitting.is_disabled()
      || self.options.preserve_modules
      || self.inline_state.has_records()
    {
      return;
    }
    let runtime = self.link_output.runtime.id();
    let Some(source) = graph.module_to_chunk[runtime] else { return };
    let chunk = &graph.chunk_table[source];
    if chunk.modules.as_slice() != [runtime]
      || !matches!(chunk.kind, ChunkKind::Common)
      || !graph.chunk_is_live(source)
      || self.link_output.entries.contains_key(&runtime)
      || graph.chunk_idx_to_reference_ids.contains_key(&source)
      || !chunk.imports_from_other_chunks.is_empty()
      || !chunk.cross_chunk_dynamic_imports.is_empty()
    {
      return;
    }

    let mut others =
      graph.chunk_table.indices().filter(|&idx| idx != source && graph.chunk_is_live(idx));
    let Some(first) = others.next() else { return };
    let single = others.next().is_none();
    let bare_builtin = if single {
      None
    } else {
      match self.runtime_start(chunk) {
        RuntimeStart::Helpers => None,
        RuntimeStart::BareBuiltin(module) => Some(module),
        RuntimeStart::Observable => return,
      }
    };
    let mut consumers = vec![];
    for (idx, chunk) in graph.chunk_table.iter_enumerated() {
      if !graph.chunk_is_live(idx) {
        continue;
      }
      if chunk.cross_chunk_dynamic_imports.contains(&source) {
        return;
      }
      if let Some(items) = chunk.imports_from_other_chunks.get(&source) {
        if let Some(builtin) = bare_builtin
          && (!items.is_empty()
            || !chunk.static_imports.starts_with(&[StaticImport::Chunk(source)])
            || chunk.static_imports.contains(&StaticImport::External(builtin)))
        {
          return;
        }
        consumers.push(idx);
      }
    }

    let hoisted = if single || bare_builtin.is_some() || consumers.is_empty() {
      None
    } else {
      self.hoisted_helpers(graph, source, &consumers)
    };
    // A single output file (including output.file and single-chunk HMR) must keep its runtime.
    let (host, local_factory) = if single {
      (first, None)
    } else if let Some(hoisted) = hoisted {
      // Every helper is a hoisted function: it is initialized before any module of the static
      // graph evaluates (ESM), or before the first require() of its file (CJS).
      // Each file prints its own hoisted `__require`, which the runtime module cannot provide.
      let copies_require = hoisted.iter().flatten().any(|h| h.helper.source.is_empty());
      let sole = match *consumers {
        [host] if !copies_require => (!graph.chunk_table[host].modules.is_empty()).then_some(host),
        _ => None,
      };
      if let Some(host) = sole.or_else(|| {
        (!copies_require).then(|| self.loaded_host(graph, source, &consumers)).flatten()
      }) {
        (host, None)
      } else {
        self.copy_helpers(graph, source, &consumers, hoisted);
        return;
      }
    } else if bare_builtin.is_some() {
      let Some(&host) = consumers.first() else { return };
      (host, None)
    } else if let Some(host) = self
      .runtime_host(graph, source, &consumers)
      .or_else(|| self.late_runtime_host(graph, source, &consumers))
    {
      (host, None)
    } else if let Some((host, factory)) = self.local_runtime_factory(graph, source, &consumers) {
      (host, Some(factory))
    } else {
      return;
    };
    if self.chunk_has_declaration_module(&graph.chunk_table[host]) {
      return;
    }

    // The runtime module owns no user code. Moving it cannot change any pair of user
    // modules' chunk assignments, including those used by sealed ESM initialization metadata.
    let mut exports = FxHashSet::default();
    for consumer in consumers {
      let chunk = &mut graph.chunk_table[consumer];
      let items = chunk.imports_from_other_chunks.shift_remove(&source).expect("runtime consumer");
      if let Some(builtin) = bare_builtin
        && consumer != host
      {
        chunk.direct_imports_from_external_modules.insert(0, (builtin, vec![]));
        chunk.static_imports[0] = StaticImport::External(builtin);
      } else if consumer != host && local_factory.is_none() {
        exports.extend(items.iter().map(|item| item.import_ref));
        if let Some(existing) = chunk.imports_from_other_chunks.get_mut(&host) {
          existing.extend(items);
        } else {
          // The host is already loaded or is the first dependency of the next chunk.
          chunk.imports_from_other_chunks.insert(host, items);
          for idx in &mut chunk.cross_chunk_imports {
            if *idx == source {
              *idx = host;
            }
          }
          chunk.static_imports[0] = StaticImport::Chunk(host);
          continue;
        }
      }
      chunk.cross_chunk_imports.retain(|&idx| idx != source);
      chunk.static_imports.retain(|&item| item != StaticImport::Chunk(source));
    }

    graph.inline_runtime_factory = local_factory;
    let removed = std::mem::take(&mut graph.chunk_table[source]);
    let target = &mut graph.chunk_table[host];
    target.modules.insert(0, runtime);
    target.depended_runtime_helper.insert(removed.depended_runtime_helper);
    if !exports.is_empty() {
      for helper in exports {
        target.exports_to_other_chunks.entry(helper).or_default();
      }
      self.assign_internal_export_names(&mut target.exports_to_other_chunks);
    }
    merge_runtime_externals(target, removed);

    if let Some(db) = self.link_output.symbol_db[runtime].as_mut() {
      for symbol in &mut db.classic_data {
        if symbol.chunk_idx == Some(source) {
          symbol.chunk_idx = Some(host);
        }
      }
    }
    graph.module_to_chunk[runtime] = Some(host);
    graph
      .post_chunk_optimization_operations
      .insert(source, PostChunkOptimizationOperation::Removed);
    graph.sorted_chunk_idx_vec.retain(|&idx| idx != source);
  }

  /// The runtime statements that each consumer needs, when all of them are hoisted functions
  /// (plus their uninitialized `var` state).
  fn hoisted_helpers(
    &mut self,
    graph: &ChunkGraph,
    source: ChunkIdx,
    consumers: &[ChunkIdx],
  ) -> Option<Vec<Vec<HoistedHelper>>> {
    let runtime = self.link_output.runtime.id();
    let node_require = (self.options.is_esm_format_with_node_platform()
      && self.options.polyfill_require)
      .then(|| self.link_output.runtime.resolve_symbol("__require"));
    let infos = &self.link_output.stmt_infos[runtime];
    let ast = self.ast_table[runtime].as_mut()?;
    let db = &self.link_output.symbol_db;
    let mut known: FxHashMap<StmtInfoIdx, HoistedHelper> = FxHashMap::default();
    let mut result = vec![];
    for &consumer in consumers {
      let mut pending: Vec<_> = graph.chunk_table[consumer].imports_from_other_chunks[&source]
        .iter()
        .map(|item| db.canonical_ref_for(item.import_ref))
        .collect();
      let mut seen = FxHashSet::default();
      while let Some(symbol) = pending.pop() {
        let &[stmt] = infos.declared_stmts_by_symbol(&symbol) else { return None };
        if !seen.insert(stmt) {
          continue;
        }
        if Some(symbol) != node_require {
          pending.extend(
            infos
              .get(stmt)
              .referenced_symbols
              .iter()
              .map(|s| db.canonical_ref_for(*s.symbol_ref())),
          );
        }
        if known.contains_key(&stmt) {
          continue;
        }
        if Some(symbol) == node_require {
          let helper = LocalRuntimeHelper {
            symbol,
            name: CompactStr::new_const("__require"),
            source: CompactStr::new_const(""),
          };
          known.insert(stmt, HoistedHelper { stmt, state: false, helper });
          continue;
        }
        let (span, state) = match ast.program().body.get(infos.source_position(stmt).0)? {
          Statement::ExportDeclaration(export) => match &export.declaration {
            Declaration::FunctionDeclaration(f) => (f.span, false),
            _ => return None,
          },
          Statement::FunctionDeclaration(f) => (f.span, false),
          Statement::VariableDeclaration(decl)
            if decl.kind == VariableDeclarationKind::Var
              && decl.declarations.iter().all(|d| d.init.is_none()) =>
          {
            (decl.span, true)
          }
          _ => return None,
        };
        known.insert(
          stmt,
          HoistedHelper {
            stmt,
            state,
            helper: LocalRuntimeHelper {
              symbol,
              name: CompactStr::new(symbol.name(db)),
              source: CompactStr::new(span.source_text(ast.source())),
            },
          },
        );
      }
      let mut helpers: Vec<_> = seen.iter().map(|stmt| known[stmt].clone()).collect();
      helpers.sort_unstable_by_key(|h| h.stmt);
      result.push(helpers);
    }
    Some(result)
  }

  /// A host that every other consumer already imports. The import keeps its position.
  fn loaded_host(
    &self,
    graph: &ChunkGraph,
    source: ChunkIdx,
    consumers: &[ChunkIdx],
  ) -> Option<ChunkIdx> {
    let esm = matches!(self.options.format, OutputFormat::Esm);
    if !esm && !matches!(self.options.format, OutputFormat::Cjs) {
      return None;
    }
    consumers.iter().copied().find(|&host| {
      let chunk = &graph.chunk_table[host];
      consumers
        .iter()
        .all(|&c| c == host || graph.chunk_table[c].imports_from_other_chunks.contains_key(&host))
        && self.can_export_helpers(graph, host)
        && (esm
          || (chunk.static_imports == [StaticImport::Chunk(source)]
            && self.has_no_implicit_imports(graph, chunk)
            && chunk.modules.iter().all(|&idx| {
              let meta = &self.link_output.metas[idx];
              matches!(meta.wrap_kind(), WrapKind::Cjs | WrapKind::Esm)
                && meta.has_included_wrapper()
            })))
    })
  }

  /// Print the helpers in each file that uses them. State must stay unique, and the copies must
  /// cost less than a separate file.
  fn copy_helpers(
    &self,
    graph: &mut ChunkGraph,
    source: ChunkIdx,
    consumers: &[ChunkIdx],
    hoisted: Vec<Vec<HoistedHelper>>,
  ) {
    let mut seen = FxHashSet::default();
    let mut extra = 0;
    for helper in hoisted.iter().flatten() {
      if !seen.insert(helper.stmt) {
        if helper.state {
          return;
        }
        extra += helper.helper.source.len();
      }
    }
    if extra > MAX_COPIED_HELPER_BYTES
      || consumers.iter().any(|&c| self.chunk_has_declaration_module(&graph.chunk_table[c]))
    {
      return;
    }
    for (&consumer, helpers) in consumers.iter().zip(hoisted) {
      let chunk = &mut graph.chunk_table[consumer];
      chunk.imports_from_other_chunks.shift_remove(&source);
      chunk.cross_chunk_imports.retain(|&idx| idx != source);
      chunk.static_imports.retain(|&item| item != StaticImport::Chunk(source));
      chunk.local_runtime_helpers = helpers.into_iter().map(|h| h.helper).collect();
    }
    graph.chunk_table[source] = Chunk::default();
    graph.module_to_chunk[self.link_output.runtime.id()] = None;
    graph
      .post_chunk_optimization_operations
      .insert(source, PostChunkOptimizationOperation::Removed);
    graph.sorted_chunk_idx_vec.retain(|&idx| idx != source);
  }

  fn runtime_host(
    &mut self,
    graph: &ChunkGraph,
    source: ChunkIdx,
    consumers: &[ChunkIdx],
  ) -> Option<ChunkIdx> {
    let runtime = StaticImport::Chunk(source);
    if let [host] = *consumers {
      let chunk = &graph.chunk_table[host];
      // CJS renders a local runtime before its generated require() calls, even in a cycle.
      // ESM evaluates imports before the body. A peer or an external can call a hoisted
      // function before helper initialization. Only a closed wrapper factory can move past that code.
      if chunk.modules.is_empty() {
        return None;
      }
      return match self.options.format {
        OutputFormat::Cjs => chunk.static_imports.starts_with(&[runtime]),
        OutputFormat::Esm => {
          self.only_commonjs_factory(chunk, source)
            || (self.has_no_implicit_imports(graph, chunk)
              && self.after_runtime(chunk, runtime).is_some_and(|imports| {
                imports.iter().all(|item| match item {
                  StaticImport::Chunk(dep) => self.inert_dependency(graph, *dep, host),
                  StaticImport::External(_) => false,
                })
              }))
        }
        _ => false,
      }
      .then_some(host);
    }

    // Every other consumer must already evaluate the runtime then the host before any
    // potentially reentrant dependency.
    if !matches!(self.options.format, OutputFormat::Esm | OutputFormat::Cjs) {
      return None;
    }
    let host = consumers
      .iter()
      .copied()
      .find(|&idx| matches!(self.after_runtime(&graph.chunk_table[idx], runtime), Some([])))?;
    if !self.has_no_implicit_imports(graph, &graph.chunk_table[host]) {
      return None;
    }
    // A CommonJS module publishes its bindings at the end of the file. A reentrant
    // require during evaluation could read a partial exports object. A private leaf
    // containing only wrapped modules constructs the wrappers without running user code.
    if matches!(self.options.format, OutputFormat::Cjs)
      && !graph.chunk_table[host].modules.iter().all(|&idx| {
        let meta = &self.link_output.metas[idx];
        matches!(meta.wrap_kind(), WrapKind::Cjs | WrapKind::Esm) && meta.has_included_wrapper()
      })
    {
      return None;
    }
    let mut checked_intermediates = FxHashSet::default();
    for &idx in consumers {
      if idx == host {
        continue;
      }
      let chunk = &graph.chunk_table[idx];
      let [StaticImport::Chunk(next), ..] = self.after_runtime(chunk, runtime)? else {
        return None;
      };
      if *next == host {
        continue;
      }
      // In ESM, [runtime, middle] followed by [runtime, host] evaluates host first.
      // Only shortcut a private, synchronous middle chunk with exactly these imports.
      // CommonJS require calls can be intercepted, so keep their original edges.
      if !matches!(self.options.format, OutputFormat::Esm)
        || !chunk.static_imports.starts_with(&[runtime, StaticImport::Chunk(*next)])
      {
        return None;
      }
      if !checked_intermediates.insert(*next) {
        continue;
      }
      let middle = &graph.chunk_table[*next];
      if !matches!(middle.kind, ChunkKind::Common)
        || middle.static_imports != [runtime, StaticImport::Chunk(host)]
        || !self.has_no_implicit_imports(graph, middle)
        || middle
          .modules
          .iter()
          .any(|&m| self.link_output.metas[m].is_tla_or_contains_tla_dependency)
      {
        return None;
      }
    }
    self.can_export_helpers(graph, host).then_some(host)
  }

  /// Keep #12334's late consumer fold when one entry loads the host first and only
  /// that entry can start the dynamic imports. Check the final files, including a
  /// sibling dynamic target that statically imports the consumer. See
  /// internal-docs/code-splitting/implementation.md#runtime-module-placement.
  fn late_runtime_host(
    &self,
    graph: &ChunkGraph,
    source: ChunkIdx,
    consumers: &[ChunkIdx],
  ) -> Option<ChunkIdx> {
    let &[a, b] = consumers else { return None };
    if !matches!(self.options.format, OutputFormat::Esm)
      || self.options.is_dev_mode_enabled()
      || self.options.experimental.is_import_defer_enabled()
      || !graph.chunk_idx_to_reference_ids.is_empty()
    {
      return None;
    }
    let runtime = StaticImport::Chunk(source);
    let files = || graph.chunk_table.iter_enumerated().filter(|(idx, _)| graph.chunk_is_live(*idx));
    [(a, b), (b, a)].into_iter().find_map(|(host, late)| {
      let leaf = &graph.chunk_table[host];
      let consumer = &graph.chunk_table[late];
      if !matches!(leaf.kind, ChunkKind::Common)
        || leaf.static_imports != [runtime]
        || !consumer.static_imports.starts_with(&[runtime])
        || consumer.imports_from_other_chunks.contains_key(&host)
        || !self.has_no_implicit_imports(graph, leaf)
        || !self.can_export_helpers(graph, host)
      {
        return None;
      }
      let (root, entry) = files().find(|(_, c)| c.cross_chunk_dynamic_imports.contains(&late))?;
      if !entry.is_user_defined_entry()
        || entry.static_imports != [StaticImport::Chunk(host)]
        || !self.has_no_implicit_imports(graph, entry)
      {
        return None;
      }
      // No other path can enter this group before the synchronous host finishes.
      let targets: FxHashSet<_> = entry.cross_chunk_dynamic_imports.iter().copied().collect();
      for (idx, chunk) in files() {
        // An importer could call a hoisted entry function before its imports run.
        if chunk.cross_chunk_imports.contains(&root) {
          return None;
        }
        if targets.contains(&idx) {
          if !matches!(chunk.kind, ChunkKind::Common) && !is_pure_dynamic_entry_chunk(chunk) {
            return None;
          }
          continue;
        }
        if chunk.cross_chunk_imports.iter().any(|dep| targets.contains(dep))
          || (idx != root
            && chunk.cross_chunk_dynamic_imports.iter().any(|dep| targets.contains(dep)))
        {
          return None;
        }
      }
      Some(host)
    })
  }

  // A native ESM import of a node: builtin cannot call back into the host. Respect
  // output.paths redirects and never move a helper across a CommonJS require.
  fn after_runtime<'a>(
    &self,
    chunk: &'a Chunk,
    runtime: StaticImport,
  ) -> Option<&'a [StaticImport]> {
    let mut rest = chunk.static_imports.strip_prefix(&[runtime])?;
    if matches!(self.options.format, OutputFormat::Esm) {
      while let [StaticImport::External(module), tail @ ..] = rest {
        let id = self.link_output.module_table[*module].id().as_str();
        if !id.starts_with("node:") || self.external_path_can_change(id) {
          break;
        }
        rest = tail;
      }
    }
    Some(rest)
  }

  // The unmodified __commonJSMin initializer captures no globals or runtime state. Its
  // only calls construct wrappers in the module body, never inside a hoisted function.
  fn only_commonjs_factory(&self, chunk: &Chunk, source: ChunkIdx) -> bool {
    matches!(chunk.imports_from_other_chunks[&source].as_slice(), [item]
      if item.import_ref == self.link_output.runtime.resolve_symbol("__commonJSMin"))
  }

  /// A dynamic CommonJS module often needs only the wrapper factory while its importer
  /// needs __toESM. Localize one call when this eliminates the standalone file. Never
  /// introduce a back edge to an entry or copy stateful interop helpers.
  fn local_runtime_factory(
    &mut self,
    graph: &ChunkGraph,
    source: ChunkIdx,
    consumers: &[ChunkIdx],
  ) -> Option<(ChunkIdx, InlineRuntimeFactory)> {
    let &[a, b] = consumers else { return None };
    let runtime = self.link_output.runtime.id();
    let (host, module, factory) = [(a, b), (b, a)].into_iter().find_map(|(host, local)| {
      let chunk = &graph.chunk_table[local];
      let [item] = chunk.imports_from_other_chunks[&source].as_slice() else { return None };
      if self.chunk_has_declaration_module(chunk)
        || self.runtime_host(graph, source, &[host]).is_none()
      {
        return None;
      }
      let module = if self.only_commonjs_factory(chunk, source) {
        chunk
          .modules
          .iter()
          .copied()
          .filter(|&idx| {
            let meta = &self.link_output.metas[idx];
            matches!(meta.wrap_kind(), WrapKind::Cjs)
              && meta.has_included_wrapper()
              && meta.commonjs_wrapper_helper(self.options.profiler_names) == "__commonJSMin"
          })
          .exactly_one()
          .ok()?
      } else if item.import_ref == self.link_output.runtime.resolve_symbol("__esmMin") {
        // A single ESM module has at most one init wrapper. CommonJS carriers and
        // deferred groups can introduce additional calls.
        let &[idx] = chunk.modules.as_slice() else { return None };
        if matches!(self.link_output.metas[idx].wrap_kind(), WrapKind::Cjs)
          || self.options.experimental.is_import_defer_enabled()
        {
          return None;
        }
        idx
      } else {
        return None;
      };
      Some((host, module, item.import_ref))
    })?;
    let infos = &self.link_output.stmt_infos[runtime];
    let &[stmt] = infos.declared_stmts_by_symbol(&factory) else { return None };
    if !infos.get(stmt).referenced_symbols.is_empty() {
      return None;
    }
    let ast = self.ast_table[runtime].as_mut()?;
    let Statement::ExportDeclaration(export) =
      ast.program().body.get(infos.source_position(stmt).0)?
    else {
      return None;
    };
    let Declaration::VariableDeclaration(decl) = &export.declaration else { return None };
    let [var] = decl.declarations.as_slice() else { return None };
    let init @ Expression::ArrowFunctionExpression(_) = var.init.as_ref()? else { return None };
    let span = init.span();
    let initializer = CompactStr::new(span.source_text(ast.source()));
    // The host may have its own wrappers or need the factory inside __commonJSShared.
    let keep = graph.chunk_table[host].imports_from_other_chunks[&source]
      .iter()
      .any(|item| item.import_ref == factory)
      || infos.iter_enumerated_without_namespace_stmt().any(|(idx, info)| {
        self.link_output.metas[runtime].stmt_info_included.has_bit(idx)
          && info.referenced_symbols.iter().any(|s| *s.symbol_ref() == factory)
      });
    Some((
      host,
      InlineRuntimeFactory {
        symbol: factory,
        module,
        initializer,
        omitted_declaration: (!keep).then_some(stmt),
      },
    ))
  }

  /// The dependency must not run code before the consumer initializes its helpers.
  /// ESM skips a bare import back to the evaluating host. A dynamic facade can also
  /// forward its entry's bindings without reading them, provided no init call is needed.
  fn inert_dependency(&mut self, graph: &ChunkGraph, dep: ChunkIdx, host: ChunkIdx) -> bool {
    let chunk = &graph.chunk_table[dep];
    let inert_imports = match chunk.kind {
      ChunkKind::Common => {
        chunk.static_imports.is_empty()
          || (chunk.static_imports == [StaticImport::Chunk(host)]
            && chunk.imports_from_other_chunks[&host].is_empty())
      }
      ChunkKind::EntryPoint { module, .. } => {
        let meta = &self.link_output.metas[module];
        is_pure_dynamic_entry_chunk(chunk)
          && graph.module_to_chunk[module] == Some(host)
          && !self.options.is_strict_execution_order_enabled()
          && !self.options.experimental.is_import_defer_enabled()
          && meta.wrap_kind().is_none()
          && !meta.has_dynamic_exports
          && chunk.static_imports == [StaticImport::Chunk(host)]
          && chunk.imports_from_other_chunks[&host].iter().all(|item| {
            !item.import_chunk_namespace
              && item.import_ref.owner == module
              && chunk.exports_to_other_chunks.contains_key(&item.import_ref)
          })
      }
    };
    inert_imports
      && !chunk.modules.is_empty()
      && chunk.import_symbol_from_external_modules.is_empty()
      && chunk.modules.iter().all(|&idx| {
        let meta = &self.link_output.metas[idx];
        !meta.is_tla_or_contains_tla_dependency
          && !meta.namespace_included
          && meta.wrap_kind().is_none()
          && self.ast_table[idx].as_mut().is_some_and(|ast| {
            crate::ast_scanner::has_independent_initialization(
              ast.program(),
              &self.link_output.symbol_db[idx].as_ref().expect("parsed module").ast_scopes,
              self.options.keep_names,
            )
          })
      })
  }

  fn has_no_implicit_imports(&self, graph: &ChunkGraph, chunk: &Chunk) -> bool {
    // An inline namespace star import is emitted in the module body, outside static_imports.
    chunk.import_symbol_from_external_modules.is_empty()
      && !chunk.modules.iter().any(|&idx| {
        let meta = &self.link_output.metas[idx];
        meta.namespace_included
          && !meta.native_chunk_namespace
          && meta.star_exports_from_external_modules.iter().any(|&rec| {
            meta.ns_star_external_re_export_emitted(
              graph.is_entry_level_star_record(idx, rec),
              self.options.format,
            )
          })
      })
  }

  /// Preserve public signatures and every namespace a caller can observe. A removed
  /// dynamic facade reads its own namespace object, independent of the host's exports.
  fn can_export_helpers(&self, chunk_graph: &ChunkGraph, host: ChunkIdx) -> bool {
    let chunk = &chunk_graph.chunk_table[host];
    let esm = matches!(self.options.format, OutputFormat::Esm);
    let extensible = match chunk.kind {
      ChunkKind::Common => chunk.preserve_entry_signature.is_none(),
      ChunkKind::EntryPoint { meta, module } => {
        esm
          && meta.is_pure_user_defined_entry()
          && chunk_graph.module_to_chunk[module] == Some(host)
          && matches!(
            chunk.preserve_entry_signature,
            Some(PreserveEntrySignatures::AllowExtension | PreserveEntrySignatures::False)
          )
      }
    };
    extensible
      && !chunk.modules.is_empty()
      && !matches!(chunk.chunk_reason_type.as_ref(), ChunkReasonType::ManualCodeSplitting { .. })
      && chunk.file_name.is_none()
      && !chunk_graph.chunk_idx_to_reference_ids.contains_key(&host)
      && !chunk_graph.merged_emitted_entries().any(|(_, idx)| idx == host)
      && chunk_graph.entry_module_to_entry_chunk.iter().all(|(&module, &idx)| {
        idx != host
          || chunk.entry_module_idx() == Some(module)
          || (esm
            && chunk_graph
              .common_chunk_exported_facade_chunk_namespace
              .get(&host)
              .is_some_and(|modules| modules.contains(&module)))
      })
      && chunk_graph.chunk_table.iter().all(|c| !c.cross_chunk_dynamic_imports.contains(&host))
      && !chunk_graph.split_async_group_chunks.contains(&host)
      && !chunk_graph.async_consumer_layers.contains_key(&host)
      && chunk.modules.iter().all(|&idx| {
        let meta = &self.link_output.metas[idx];
        !meta.native_chunk_namespace && !meta.is_tla_or_contains_tla_dependency
      })
  }

  fn runtime_start(&self, chunk: &Chunk) -> RuntimeStart {
    let idx = self.link_output.runtime.id();
    let modules = &self.link_output.module_table;
    let Some(runtime) = modules[idx].as_normal() else { return RuntimeStart::Observable };
    if !runtime.importers.is_empty()
      || self.link_output.metas[idx].is_tla_or_contains_tla_dependency
      || !self.link_output.runtime.modified_by_plugins().is_empty()
    {
      return RuntimeStart::Observable;
    }

    let mut imports = runtime.import_records.iter();
    let Some(record) = imports.next() else {
      return if runtime.side_effects.has_side_effects() {
        RuntimeStart::Observable
      } else {
        RuntimeStart::Helpers
      };
    };
    let Some(builtin) = record.resolved_module else { return RuntimeStart::Observable };
    if imports.next().is_some()
      || modules[builtin].as_external().is_none_or(|m| m.id.as_str() != "node:module")
      || self.external_path_can_change("node:module")
    {
      return RuntimeStart::Observable;
    }
    if !runtime.side_effects.has_side_effects()
      && !modules[builtin].side_effects().has_side_effects()
    {
      return RuntimeStart::Helpers;
    }

    // With tree shaking off, the generated runtime can survive solely for node:module.
    // Preserve the bare import in every consumer. Native ESM loads the builtin once.
    if self.options.is_esm_format_with_node_platform()
      && self.options.treeshake.is_none()
      && !self.options.is_dev_mode_enabled()
      && chunk.exports_to_other_chunks.is_empty()
      && chunk.static_imports == [StaticImport::External(builtin)]
    {
      RuntimeStart::BareBuiltin(builtin)
    } else {
      RuntimeStart::Observable
    }
  }

  /// `output.paths` can redirect an external module id after this step. A `paths` function is only
  /// evaluated later during rendering, so treat it conservatively as a possible redirect.
  fn external_path_can_change(&self, id: &str) -> bool {
    match &self.options.paths {
      None => false,
      Some(PathsOutputOption::FxHashMap(paths)) => paths.contains_key(id),
      Some(PathsOutputOption::Fn(_)) => true,
    }
  }

  /// Declaration plugins discard generated runtime statements in `renderChunk`, so declaration
  /// chunks cannot host executable helpers.
  fn chunk_has_declaration_module(&self, chunk: &Chunk) -> bool {
    chunk.modules.iter().any(|&module_idx| {
      self.link_output.module_table[module_idx].as_normal().is_some_and(|module| {
        [".d.ts", ".d.mts", ".d.cts"].iter().any(|suffix| module.id.as_str().ends_with(suffix))
      })
    })
  }
}

// The generated Node ESM runtime can import node:module. Single-file builds may also
// have plugin-supplied imports. Keep each external once and carry all its bindings.
fn merge_runtime_externals(target: &mut Chunk, runtime: Chunk) {
  target.import_symbol_from_external_modules.extend(runtime.import_symbol_from_external_modules);
  for (module, mut names) in runtime.direct_imports_from_external_modules.into_iter().rev() {
    if let Some(i) =
      target.direct_imports_from_external_modules.iter().position(|(id, _)| *id == module)
    {
      names.extend(target.direct_imports_from_external_modules.remove(i).1);
    }
    target.direct_imports_from_external_modules.insert(0, (module, names));
    target.static_imports.retain(|&item| item != StaticImport::External(module));
    target.static_imports.insert(0, StaticImport::External(module));
  }
  if !target.import_symbol_from_external_modules.is_empty() {
    for (module, _) in &target.direct_imports_from_external_modules {
      target.import_symbol_from_external_modules.shift_remove(module);
    }
  }
  for module in runtime.dynamic_imports_from_external_modules {
    if !target.dynamic_imports_from_external_modules.contains(&module) {
      target.dynamic_imports_from_external_modules.push(module);
    }
  }
}
