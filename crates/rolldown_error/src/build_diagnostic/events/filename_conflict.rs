use crate::{types::diagnostic_options::DiagnosticOptions, types::event_kind::EventKind};
use arcstr::ArcStr;

use super::BuildEvent;

#[derive(Debug)]
pub enum FilenameConflict {
  File(ArcStr),
  FileAndDirectory { directory: ArcStr, file: ArcStr },
}

impl BuildEvent for FilenameConflict {
  fn kind(&self) -> crate::types::event_kind::EventKind {
    EventKind::FilenameConflict
  }

  fn message(&self, _opts: &DiagnosticOptions) -> String {
    match self {
      Self::File(filename) => {
        format!(
          "The emitted file {filename} overwrites a previously emitted file of the same name."
        )
      }
      Self::FileAndDirectory { directory, file } => {
        format!(
          "The emitted file {directory} conflicts with the emitted file {file}, which needs {directory} to be a directory."
        )
      }
    }
  }
}
