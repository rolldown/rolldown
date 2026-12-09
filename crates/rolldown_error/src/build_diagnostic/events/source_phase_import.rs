use arcstr::ArcStr;
use oxc::span::Span;

use crate::{
  build_diagnostic::diagnostic::Diagnostic,
  types::{diagnostic_options::DiagnosticOptions, event_kind::EventKind},
};

use super::BuildEvent;

/// A source phase import (`import source x from 'mod'` or `import.source('mod')`) that Rolldown
/// cannot bundle. The codes are the same as in Rollup.
/// See internal-docs/source-phase-imports/implementation.md.
#[derive(Debug)]
pub struct SourcePhaseImport {
  pub(crate) kind: SourcePhaseImportKind,
  pub(crate) source: ArcStr,
  pub(crate) filename: ArcStr,
  pub(crate) span: Span,
  pub(crate) message: String,
}

#[derive(Debug, Clone, Copy)]
pub enum SourcePhaseImportKind {
  /// The importee is bundled, but it has no source representation (a JavaScript module).
  NonExternal,
  /// The output format cannot express a static source phase import of an external, or the
  /// `experimental.wasmSourcePhase` strategy cannot work in the output.
  FormatUnsupported,
}

impl BuildEvent for SourcePhaseImport {
  fn kind(&self) -> EventKind {
    match self.kind {
      SourcePhaseImportKind::NonExternal => EventKind::NonExternalSourcePhaseImportError,
      SourcePhaseImportKind::FormatUnsupported => EventKind::SourcePhaseFormatUnsupportedError,
    }
  }

  fn id(&self) -> Option<String> {
    Some(self.filename.to_string())
  }

  fn on_diagnostic(&self, diagnostic: &mut Diagnostic, opts: &DiagnosticOptions) {
    diagnostic.title.clone_from(&self.message);

    let file_id =
      diagnostic.add_file(opts.stabilize_path(self.filename.as_str()), self.source.clone());
    diagnostic.add_label(&file_id, self.span.start..self.span.end, String::new());
  }

  fn message(&self, _opts: &DiagnosticOptions) -> String {
    self.message.clone()
  }
}
