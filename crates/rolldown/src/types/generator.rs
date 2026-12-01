use oxc_index::IndexVec;
use oxc_str::CompactStr;
use rolldown_common::{
  Chunk, ChunkIdx, InstantiatedChunk, ModuleIdx, ModuleRenderOutput, NormalizedBundlerOptions,
  OutputExports, PathsOutputOption, SymbolRef, UsedSymbolRefs,
};
use rolldown_error::BuildDiagnostic;
use rolldown_plugin::SharedPluginDriver;
use rolldown_utils::{ecmascript::property_access_str, indexmap::FxIndexMap};
use rustc_hash::FxHashMap;

use crate::{
  chunk_graph::ChunkGraph,
  stages::{
    generate_stage::{
      CarriedRender, InlineCommonChunksState, InlineReader,
      order_wrap_state::{EsmInitTarget, OrderWrapState},
    },
    link_stage::LinkStageOutput,
  },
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
  pub module_id_to_codegen_ret: Vec<Option<ModuleRenderOutput>>,
  /// The printed bodies of the roots and the members of the deferred groups of the chunk
  /// (`render_normal_module_group_body`). `module_id_to_codegen_ret` has their declarations.
  pub group_body_codegen_rets: FxHashMap<ModuleIdx, ModuleRenderOutput>,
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
  /// `experimentalInlineCommonChunks` decisions: which chunks are records, who carries and reads
  /// them, and the bridge names.
  pub inline_state: &'a InlineCommonChunksState,
  /// The records this file carries, each finalized and printed for this file, dependencies first.
  pub carried_renders: Vec<CarriedRender>,
  pub hoisted_keep_names: &'a FxHashMap<ModuleIdx, Vec<(CompactStr, CompactStr)>>,
  /// PoC: set when this chunk's DCE ran on its AST (`chunk_ast_dce`).
  pub chunk_ast_dce: Option<crate::stages::generate_stage::chunk_ast_dce::ChunkAstDceOutput>,
  pub defer_ast: bool,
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
      let canonical_ns_name = if self.order_wrap_state.is_order_cjs_carrier_namespace(namespace_ref)
        || self.inline_bridge_pattern(namespace_ref, cur_chunk_idx).is_some()
        || (matches!(self.options.format, rolldown_common::OutputFormat::Cjs)
          && self.link_output.module_table[namespace_ref.owner].namespace_object_ref()
            == Some(namespace_ref)
          && symbol_db.get(namespace_ref).chunk_idx.is_some_and(|owner| owner != cur_chunk_idx))
      {
        self.finalized_string_pattern_for_symbol_ref(namespace_ref, cur_chunk_idx, canonical_names)
      } else {
        symbol_db.canonical_name_for_or_original(namespace_ref, canonical_names).to_string()
      };
      let property_name = &ns_alias.property_name;
      return property_access_str(&canonical_ns_name, property_name);
    }

    if self.link_output.module_table[canonical_ref.owner].is_external() {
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

          let exporter_chunk = &self.chunk_graph.chunk_table[chunk_idx_of_canonical_symbol];
          let exported_name = &exporter_chunk.exports_to_other_chunks[&canonical_ref][0];
          if exported_name == "default" {
            // Use the exporter chunk's actual `output_exports`, not the user-level
            // `options.exports`. Each chunk decides its own export mode (e.g. under
            // `preserveModules`, one non-entry module can emit `module.exports = ...` while
            // another emits `exports.default = ...`), so the access pattern must match what the
            // exporter actually renders.
            match exporter_chunk.output_exports {
              OutputExports::Default => require_binding.clone(),
              OutputExports::Named => {
                rolldown_utils::ecmascript::property_access_str(require_binding, exported_name)
              }
              // `Auto` is always resolved away by `determine_export_mode`. `None`
              // is unreachable here because we just indexed
              // `exports_to_other_chunks[canonical_ref]` successfully — a non-empty
              // entry means the chunk has at least one cross-chunk export, which
              // forces `output_exports` to `Default` or `Named` (entry chunks via
              // `determine_export_mode`; common chunks are unconditionally `Named`).
              OutputExports::Auto | OutputExports::None => unreachable!(),
            }
          } else {
            rolldown_utils::ecmascript::property_access_str(require_binding, exported_name)
          }
        } else {
          self.canonical_name_for(canonical_names, canonical_ref).to_string()
        }
      }
      _ => self.canonical_name_for(canonical_names, canonical_ref).to_string(),
    }
  }

  /// Finalized symbol value, built directly so output generation never reparses expressions.
  pub fn finalized_expr_for_symbol_ref<'ast>(
    &self,
    symbol_ref: SymbolRef,
    reader: ChunkIdx,
    builder: &oxc::ast::builder::AstBuilder<'ast>,
  ) -> oxc::ast::ast::Expression<'ast> {
    use oxc::{
      ast::ast::{Expression, IdentifierName, Str},
      span::SPAN,
    };
    fn identifier<'a>(name: &str, builder: &oxc::ast::builder::AstBuilder<'a>) -> Expression<'a> {
      Expression::new_identifier(SPAN, Str::from_str_in(name, builder), builder)
    }
    fn member<'a>(
      object: Expression<'a>,
      name: &str,
      builder: &oxc::ast::builder::AstBuilder<'a>,
    ) -> Expression<'a> {
      if oxc::syntax::identifier::is_identifier_name(name) {
        Expression::new_static_member_expression(
          SPAN,
          object,
          IdentifierName::new(SPAN, Str::from_str_in(name, builder), builder),
          false,
          builder,
        )
      } else {
        Expression::new_computed_member_expression(
          SPAN,
          object,
          Expression::new_string_literal(SPAN, Str::from_str_in(name, builder), None, builder),
          false,
          builder,
        )
      }
    }
    let db = &self.link_output.symbol_db;
    if !symbol_ref.is_declared_in_root_scope(db) {
      return identifier(self.canonical_name_for(&self.chunk.canonical_names, symbol_ref), builder);
    }
    let canonical = db.canonical_ref_for(symbol_ref);
    if let Some(alias) = &db.get(canonical).namespace_alias {
      let namespace = if self.order_wrap_state.is_order_cjs_carrier_namespace(alias.namespace_ref)
        || self
          .inline_state
          .bridge_read(
            InlineReader { file: self.chunk_idx, reader },
            db.canonical_ref_for(alias.namespace_ref),
            db,
            self.chunk_graph,
          )
          .is_some()
      {
        self.finalized_expr_for_symbol_ref(alias.namespace_ref, reader, builder)
      } else {
        identifier(
          db.canonical_name_for_or_original(alias.namespace_ref, &self.chunk.canonical_names),
          builder,
        )
      };
      return member(namespace, &alias.property_name, builder);
    }
    if self.link_output.module_table[canonical.owner].is_external() {
      return identifier(
        db.canonical_name_for_or_original(canonical, &self.chunk.canonical_names),
        builder,
      );
    }
    if let Some((bridge, name)) = self.inline_state.bridge_read(
      InlineReader { file: self.chunk_idx, reader },
      canonical,
      db,
      self.chunk_graph,
    ) {
      return member(identifier(bridge, builder), name, builder);
    }
    if matches!(self.options.format, rolldown_common::OutputFormat::Cjs) {
      let owner = db.get(canonical).chunk_idx.expect("root symbol belongs to a chunk");
      if owner != reader {
        let binding =
          &self.chunk_graph.chunk_table[reader].require_binding_names_for_other_chunks[&owner];
        let exporter = &self.chunk_graph.chunk_table[owner];
        let name = &exporter.exports_to_other_chunks[&canonical][0];
        let value = identifier(binding, builder);
        if name == "default" && matches!(exporter.output_exports, OutputExports::Default) {
          return value;
        }
        return member(value, name, builder);
      }
    }
    identifier(self.canonical_name_for(&self.chunk.canonical_names, canonical), builder)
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
  pub pending_ast: Option<crate::stages::generate_stage::chunk_ast_dce::PendingChunk>,
  /// Addon fragments can alter tokenization across module boundaries.
  pub minify_rendered_text: bool,
  pub property_cache: Option<oxc::minifier::ManglePropertyCache>,
  pub envelope: Option<(String, String)>,
  pub wrapped_plan: Option<crate::ecmascript::WrappedPlan>,
}
