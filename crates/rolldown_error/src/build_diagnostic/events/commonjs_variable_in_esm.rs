use arcstr::ArcStr;
use oxc::span::Span;

use crate::{
  build_diagnostic::diagnostic::Diagnostic, types::diagnostic_options::DiagnosticOptions,
};

use super::BuildEvent;

/// Only record start offset for efficiency and simplicity
#[derive(Debug)]
pub enum CjsExportSpan {
  Module(Span),
  Exports(Span),
}
impl CjsExportSpan {
  pub fn start(&self) -> u32 {
    match self {
      CjsExportSpan::Module(span) | CjsExportSpan::Exports(span) => span.start,
    }
  }

  pub fn end(&self) -> u32 {
    match self {
      CjsExportSpan::Module(span) | CjsExportSpan::Exports(span) => span.end,
    }
  }
}

/// The syntax that makes the file an ECMAScript module.
#[derive(Debug, Clone, Copy)]
pub enum EsmSyntaxSpan {
  Export(Span),
  TopLevelAwait(Span),
}

#[derive(Debug)]
pub struct CommonJsVariableInEsm {
  pub filename: String,
  pub source: ArcStr,
  pub esm_syntax_span: EsmSyntaxSpan,
  pub cjs_export_ident_span: CjsExportSpan,
}

impl BuildEvent for CommonJsVariableInEsm {
  fn kind(&self) -> crate::types::event_kind::EventKind {
    crate::types::event_kind::EventKind::CommonJsVariableInEsm
  }

  fn id(&self) -> Option<String> {
    Some(self.filename.clone())
  }

  fn message(&self, _opts: &DiagnosticOptions) -> String {
    let variable = match self.cjs_export_ident_span {
      CjsExportSpan::Module(_) => "module",
      CjsExportSpan::Exports(_) => "exports",
    };
    format!(
      "The CommonJS `{variable}` variable is treated as a global variable in an ECMAScript module and may not work as expected"
    )
  }

  fn on_diagnostic(&self, diagnostic: &mut Diagnostic, opts: &DiagnosticOptions) {
    let filename = opts.stabilize_path(&self.filename);

    let file_id = diagnostic.add_file(filename, self.source.clone());
    diagnostic.add_label(
      &file_id,
      self.cjs_export_ident_span.start()..self.cjs_export_ident_span.end(),
      String::new(),
    );

    let (span, reason) = match self.esm_syntax_span {
      EsmSyntaxSpan::Export(span) => (span, "the `export` keyword"),
      EsmSyntaxSpan::TopLevelAwait(span) => (span, "the top-level `await`"),
    };
    diagnostic.add_label(
      &file_id,
      span.start..span.end,
      format!("This file is considered to be an ECMAScript module because of {reason} here:"),
    );
  }
}
