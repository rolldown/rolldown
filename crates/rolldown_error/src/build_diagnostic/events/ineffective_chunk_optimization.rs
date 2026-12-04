use std::fmt::Write as _;

use super::BuildEvent;
use crate::{types::diagnostic_options::DiagnosticOptions, types::event_kind::EventKind};

/// How a module of one chunk on the cycle comes to import a module of the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChunkCycleEdgeKind {
  /// `importer`, an entry, re-exports from `imported`, and nothing uses that re-export.
  UnusedReexport,
  /// `importer` reaches `imported` only through a re-export: its own (`export *`,
  /// `export { x } from`) or a chain of them.
  Reexport,
  /// `importer` imports `imported` directly.
  Import,
}

/// One edge of an import cycle in the chunk graph that `avoidRedundantChunkLoads` plans on, as a
/// module of the importing chunk and a module of the imported chunk.
#[derive(Debug, Clone)]
pub struct ChunkCycleEdge {
  pub importer: String,
  pub imported: String,
  pub kind: ChunkCycleEdgeKind,
}

#[derive(Debug)]
pub struct IneffectiveChunkOptimization {
  pub cycles: Vec<Vec<ChunkCycleEdge>>,
}

const MAX_CYCLES: usize = 5;

impl BuildEvent for IneffectiveChunkOptimization {
  fn kind(&self) -> EventKind {
    EventKind::IneffectiveChunkOptimization
  }

  fn message(&self, opts: &DiagnosticOptions) -> String {
    let mut message = format!(
      "`avoidRedundantChunkLoads` cannot fold modules into the chunks that already load them: the chunk graph it plans on has {} import cycle(s) before any fold. A module loaded as an entry keeps every re-export, used or not, so an unused re-export still counts as an import. Break the cycle there: import the value from the module that declares it, or remove the re-export.",
      self.cycles.len()
    );
    for (index, cycle) in self.cycles.iter().take(MAX_CYCLES).enumerate() {
      let _ = write!(message, "\n  Cycle {}:", index + 1);
      for edge in cycle {
        let importer = opts.stabilize_path(&edge.importer);
        let imported = opts.stabilize_path(&edge.imported);
        let _ = match edge.kind {
          ChunkCycleEdgeKind::UnusedReexport => write!(
            message,
            "\n    {importer} re-exports from {imported}, and nothing uses that re-export"
          ),
          ChunkCycleEdgeKind::Reexport => {
            write!(message, "\n    {importer} re-exports from {imported}")
          }
          ChunkCycleEdgeKind::Import => write!(message, "\n    {importer} imports {imported}"),
        };
      }
    }
    if self.cycles.len() > MAX_CYCLES {
      let _ = write!(message, "\n  ... and {} more", self.cycles.len() - MAX_CYCLES);
    }
    message
  }

  fn id(&self) -> Option<String> {
    self.cycles.first().and_then(|cycle| cycle.first()).map(|edge| edge.importer.clone())
  }

  fn ids(&self) -> Option<Vec<String>> {
    Some(
      self
        .cycles
        .iter()
        .flatten()
        .flat_map(|edge| [edge.importer.clone(), edge.imported.clone()])
        .collect(),
    )
  }
}
