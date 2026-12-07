use oxc_index::IndexVec;
use oxc_str::CompactStr;
use rolldown_common::{
  Chunk, ChunkIdx, InstantiatedChunk, ModuleIdx, NormalModule, NormalizedBundlerOptions,
  OutputExports, PathsOutputOption, SymbolRef, UsedSymbolRefs,
};
use rolldown_error::BuildDiagnostic;
use rolldown_plugin::SharedPluginDriver;
use rolldown_utils::{ecmascript::property_access_str, indexmap::FxIndexMap};
use rustc_hash::FxHashMap;

use crate::{
  chunk_graph::ChunkGraph,
  hmr::module_graph_delta::DevRowsView,
  stages::{
    generate_stage::{
      CarriedRender, InlineCommonChunksState, InlineReader,
      order_wrap_state::{EsmInitTarget, OrderWrapState},
    },
    link_stage::LinkStageOutput,
  },
  utils::external_import_interop::external_namespace_import_origin,
};

pub struct GenerateContext<'a> {
  pub chunk_idx: ChunkIdx,
  pub chunk: &'a Chunk,
  pub options: &'a NormalizedBundlerOptions,
  pub link_output: &'a LinkStageOutput,
  /// Sealed record of inclusion-fixpoint liveness; see [`UsedSymbolRefs`].
  pub used_symbol_refs: &'a UsedSymbolRefs,
  pub order_wrap_state: &'a OrderWrapState,
  pub chunk_graph: &'a ChunkGraph,
  pub plugin_driver: &'a SharedPluginDriver,
  /// The key of the map is exported item symbol,
  /// the value of the map is optional alias. e.g.
  /// - chunkB.js
  /// ```js
  /// export const a = 10000000;
  /// export {a as b}; // symbol_ref points to `a`, and alias is `b`
  /// ```
  pub render_export_items_index_vec: &'a IndexVec<ChunkIdx, FxIndexMap<SymbolRef, Vec<CompactStr>>>,
  /// Pre-resolved paths for external modules (always a `FxHashMap` variant).
  /// Used instead of `options.paths` in sync rendering code to avoid deadlocks.
  pub resolved_paths: Option<&'a PathsOutputOption>,
  /// `inlineChunks` decisions: which chunks are records, who carries and reads
  /// them, and the bridge names.
  pub inline_state: &'a InlineCommonChunksState,
  /// The records this file carries, each finalized and printed for this file, dependencies first.
  pub carried_renders: Vec<CarriedRender>,
  pub hoisted_keep_names: &'a FxHashMap<ModuleIdx, Vec<(CompactStr, CompactStr)>>,
  /// `Some` in dev mode.
  pub dev_rows: Option<&'a DevRowsView>,
}

impl GenerateContext<'_> {
  pub fn esm_init_target(&self, module_idx: ModuleIdx) -> Option<EsmInitTarget> {
    self.order_wrap_state.esm_init_target(module_idx, &self.link_output.metas[module_idx])
  }

  /// A `SymbolRef` might be identifier or a property access. This function will return correct string pattern for the symbol.
  pub fn finalized_string_pattern_for_symbol_ref(
    &self,
    symbol_ref: SymbolRef,
    cur_chunk_idx: ChunkIdx,
    canonical_names: &FxHashMap<SymbolRef, CompactStr>,
  ) -> String {
    let symbol_db = &self.link_output.symbol_db;
    if !symbol_ref.is_declared_in_root_scope(symbol_db) {
      // No fancy things on none root scope symbols
      return self.canonical_name_for(canonical_names, symbol_ref).to_string();
    }

    let canonical_ref = symbol_db.canonical_ref_for(symbol_ref);
    let canonical_symbol = symbol_db.get(canonical_ref);
    let namespace_alias = &canonical_symbol.namespace_alias;
    if let Some(ns_alias) = namespace_alias {
      // Resolve the namespace binding before appending the property.
      // A module namespace in another CommonJS chunk uses the owning chunk's require binding.
      // A namespace in an inline record uses the consumer's bridge.
      let namespace_ref = ns_alias.namespace_ref;
      let ns_canonical = symbol_db.canonical_ref_for(namespace_ref);
      let canonical_ns_name = if self.order_wrap_state.is_order_cjs_carrier_namespace(namespace_ref)
        || self.inline_bridge_pattern(namespace_ref, cur_chunk_idx).is_some()
        || self.imports_symbol_from_other_chunk(namespace_ref, cur_chunk_idx)
        || (matches!(self.options.format, rolldown_common::OutputFormat::Cjs)
          && self.link_output.module_table[namespace_ref.owner].namespace_object_ref()
            == Some(namespace_ref)
          && symbol_db.get(namespace_ref).chunk_idx.is_some_and(|owner| owner != cur_chunk_idx))
      {
        self.finalized_string_pattern_for_symbol_ref(namespace_ref, cur_chunk_idx, canonical_names)
      } else if self.link_output.module_table[ns_canonical.owner].is_external() {
        // Pick the external wrapper using the alias holder's own import mode, not the exporting
        // entry's format, so a re-exported default matches the source module's binding.
        let alias_holder_is_node_esm = self.link_output.module_table[canonical_ref.owner]
          .as_normal()
          .is_some_and(NormalModule::should_consider_node_esm_spec_for_static_import);
        if alias_holder_is_node_esm
          && let Some(node_mode_name) = self.chunk_graph.chunk_table[cur_chunk_idx]
            .node_mode_external_ns_names
            .get(&ns_canonical)
        {
          node_mode_name.to_string()
        } else {
          symbol_db.canonical_name_for_or_original(namespace_ref, canonical_names).to_string()
        }
      } else {
        symbol_db.canonical_name_for_or_original(namespace_ref, canonical_names).to_string()
      };
      let property_name = &ns_alias.property_name;
      return property_access_str(&canonical_ns_name, property_name);
    }

    if self.link_output.module_table[canonical_ref.owner].is_external() {
      let chunk = &self.chunk_graph.chunk_table[cur_chunk_idx];
      let origin_is_node_esm = external_namespace_import_origin(
        &self.link_output.module_table.modules,
        &self.link_output.metas,
        symbol_ref,
        canonical_ref.owner,
      )
      .and_then(|origin| self.link_output.module_table[origin].as_normal())
      .is_some_and(NormalModule::should_consider_node_esm_spec_for_static_import);
      if origin_is_node_esm
        && let Some(node_mode_name) = chunk.node_mode_external_ns_names.get(&canonical_ref)
      {
        return node_mode_name.to_string();
      }
      let namespace = symbol_db.canonical_name_for_or_original(canonical_ref, canonical_names);
      return namespace.to_string();
    }

    if let Some(bridged) = self.inline_bridge_pattern(canonical_ref, cur_chunk_idx) {
      return bridged;
    }

    match self.options.format {
      rolldown_common::OutputFormat::Cjs => {
        let chunk_idx_of_canonical_symbol = canonical_symbol.chunk_idx.unwrap_or_else(|| {
          // Scoped symbols don't get assigned a `ChunkIdx`. There are skipped for performance reason, because they are surely
          // belong to the chunk they are declared in and won't link to other chunks.
          let symbol_name = canonical_ref.name(symbol_db);
          let module_id = self.link_output.module_table[canonical_ref.owner].stable_id();
          panic!(
            "Symbol `{symbol_name}` in module `{module_id}` is not in any chunk, which is unexpected"
          );
        });

        let is_symbol_in_other_chunk = cur_chunk_idx != chunk_idx_of_canonical_symbol;
        if is_symbol_in_other_chunk {
          // In cjs output, we need convert the `import { foo } from 'foo'; console.log(foo);`;
          // If `foo` is split into another chunk, we need to convert the code `console.log(foo);` to `console.log(require_xxxx.foo);`
          // instead of keeping `console.log(foo)` as we did in esm output. The reason here is we need to keep live binding in cjs output.

          let require_binding = &self.chunk_graph.chunk_table[cur_chunk_idx]
            .require_binding_names_for_other_chunks[&chunk_idx_of_canonical_symbol];

          if self.link_output.metas[canonical_ref.owner]
            .is_native_namespace(&self.link_output.module_table[canonical_ref.owner], canonical_ref)
          {
            return require_binding.clone();
          }

          let exporter_chunk = &self.chunk_graph.chunk_table[chunk_idx_of_canonical_symbol];
          // `merge_cjs_namespace` may re-link after cross-chunk linking; fall back to `symbol_ref`.
          let exported_name = exporter_chunk
            .exports_to_other_chunks
            .get(&canonical_ref)
            .or_else(|| exporter_chunk.exports_to_other_chunks.get(&symbol_ref))
            .expect("symbol imported from other chunk should be exported")[0]
            .as_str();
          if exported_name == "default" {
            // Use the exporter chunk's actual `output_exports`, not the user-level
            // `options.exports`. Each chunk decides its own export mode (e.g. under
            // `preserveModules`, one non-entry module can emit `module.exports = ...` while
            // another emits `exports.default = ...`), so the access pattern must match what the
            // exporter actually renders.
            match exporter_chunk.output_exports {
              OutputExports::Default => require_binding.clone(),
              OutputExports::Named => property_access_str(require_binding, exported_name),
              // `Auto` is always resolved away by `determine_export_mode`. `None`
              // is unreachable here because we just indexed
              // `exports_to_other_chunks[canonical_ref]` successfully — a non-empty
              // entry means the chunk has at least one cross-chunk export, which
              // forces `output_exports` to `Default` or `Named` (entry chunks via
              // `determine_export_mode`; common chunks are unconditionally `Named`).
              OutputExports::Auto | OutputExports::None => unreachable!(),
            }
          } else {
            property_access_str(require_binding, exported_name)
          }
        } else {
          self.canonical_name_for(canonical_names, canonical_ref).to_string()
        }
      }
      _ => self.canonical_name_for(canonical_names, canonical_ref).to_string(),
    }
  }

  /// Whether `cur_chunk_idx` imports `symbol_ref` from another chunk via CJS `require()`.
  fn imports_symbol_from_other_chunk(
    &self,
    symbol_ref: SymbolRef,
    cur_chunk_idx: ChunkIdx,
  ) -> bool {
    let canonical_ref = self.link_output.symbol_db.canonical_ref_for(symbol_ref);
    let Some(chunk_idx) = self.link_output.symbol_db.get(canonical_ref).chunk_idx else {
      return false;
    };
    chunk_idx != cur_chunk_idx
      && self.chunk_graph.chunk_table[cur_chunk_idx]
        .require_binding_names_for_other_chunks
        .contains_key(&chunk_idx)
      && (self.chunk_graph.chunk_table[chunk_idx]
        .exports_to_other_chunks
        .contains_key(&canonical_ref)
        || self.chunk_graph.chunk_table[chunk_idx]
          .exports_to_other_chunks
          .contains_key(&symbol_ref))
  }

  /// `bridge.name` when `canonical_ref` is owned by an inline common chunk record that
  /// `cur_chunk_idx` (this file, or a record printed in it) reads through a bridge.
  fn inline_bridge_pattern(
    &self,
    canonical_ref: SymbolRef,
    cur_chunk_idx: ChunkIdx,
  ) -> Option<String> {
    let canonical_ref = self.link_output.symbol_db.canonical_ref_for(canonical_ref);
    let reader = InlineReader { file: self.chunk_idx, reader: cur_chunk_idx };
    let (bridge, export_name) = self.inline_state.bridge_read(
      reader,
      canonical_ref,
      &self.link_output.symbol_db,
      self.chunk_graph,
    )?;
    Some(property_access_str(bridge, export_name))
  }

  fn canonical_name_for<'name>(
    &'name self,
    canonical_names: &'name FxHashMap<SymbolRef, CompactStr>,
    symbol: SymbolRef,
  ) -> &'name str {
    let symbol_db = &self.link_output.symbol_db;
    symbol_db.canonical_name_for_or_original(symbol, canonical_names)
  }
}

pub struct GenerateOutput {
  pub chunk: InstantiatedChunk,
  pub warnings: Vec<BuildDiagnostic>,
}
