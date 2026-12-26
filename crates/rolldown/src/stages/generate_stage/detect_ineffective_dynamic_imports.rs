use rolldown_error::{BuildDiagnostic, EventKindSwitcher};

use rolldown_common::PostChunkOptimizationOperation;

use crate::chunk_graph::ChunkGraph;

use super::GenerateStage;

impl GenerateStage<'_> {
  pub fn detect_ineffective_dynamic_imports(&mut self, chunk_graph: &ChunkGraph) {
    if self.options.code_splitting.is_disabled()
      || !self.options.is_check_enabled(EventKindSwitcher::IneffectiveDynamicImport)
    {
      return;
    }

    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if matches!(
        chunk_graph.post_chunk_optimization_operations.get(&chunk_idx),
        Some(PostChunkOptimizationOperation::Removed)
      ) {
        continue;
      }
      // An inline common chunk record is no file; its modules are checked through the files that
      // carry them, whose `module_ids` list them.
      if self.inline_state.is_record(chunk_idx) {
        continue;
      }
      let pre_rendered_chunk =
        chunk.pre_rendered_chunk.as_ref().expect("Should have pre_rendered_chunk");

      for module_idx in &chunk.modules {
        let Some(module) = self.link_output.module_table[*module_idx].as_normal() else {
          continue;
        };

        if module.ecma_view.importers.is_empty() || module.ecma_view.dynamic_importers.is_empty() {
          continue;
        }

        let has_ineffective = module.ecma_view.dynamic_importers.iter().any(|importer_id| {
          !importer_id.is_in_node_modules() && pre_rendered_chunk.module_ids.contains(importer_id)
        });

        if has_ineffective {
          self.link_output.diagnostics.push(
            BuildDiagnostic::ineffective_dynamic_import(
              // See internal-docs/source-phase-imports/implementation.md.
              module.id.without_source_phase().into_owned(),
              module.ecma_view.importers.iter().map(ToString::to_string).collect(),
              module.ecma_view.dynamic_importers.iter().map(ToString::to_string).collect(),
            )
            .with_severity_warning(),
          );
        }
      }
    }
  }
}
