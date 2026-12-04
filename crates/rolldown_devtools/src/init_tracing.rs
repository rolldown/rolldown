use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tracing_subscriber::{Layer as _, fmt};

use crate::devtools_formatter::DevtoolsFormatter;
use crate::devtools_layer::DevtoolsLayer;
use crate::writer::{self, LogCommand};

static IS_INITIALIZED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct DebugTracer {
  session_id: Arc<str>,
}

impl DebugTracer {
  #[must_use]
  pub fn init(session_id: Arc<str>, cwd: PathBuf) -> Self {
    // Registered per session, before the process-wide subscriber guard, so every session resolves its own log paths.
    writer::send(LogCommand::SetSessionCwd { session_id: session_id.as_ref().to_string(), cwd });

    let tracer = Self { session_id };
    if IS_INITIALIZED.swap(true, std::sync::atomic::Ordering::SeqCst) {
      return tracer;
    }

    rolldown_tracing::set_devtools_layer(
      DevtoolsLayer.and_then(fmt::layer().event_format(DevtoolsFormatter)).boxed(),
    );

    tracer
  }
}

impl Drop for DebugTracer {
  fn drop(&mut self) {
    // Best-effort cleanup path. Callers that need "file readable after this
    // call" semantics should use `flush_session(...)` instead, which returns a
    // receiver signalled after the writer thread drains this session.
    writer::send(LogCommand::CloseSession {
      session_id: self.session_id.as_ref().to_string(),
      ack: None,
    });
  }
}

#[derive(Debug, Clone)]

pub struct Session {
  pub id: Arc<str>,
  pub span: tracing::Span,
}

impl Session {
  pub fn new(id: Arc<str>, span: tracing::Span) -> Self {
    Self { id, span }
  }

  pub fn dummy() -> Self {
    let session_id = Arc::from("unknown_session");
    Self { id: session_id, span: tracing::Span::none() }
  }
}
