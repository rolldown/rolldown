// Runs as its own integration-test binary (own process) because the global
// subscriber can be installed only once per process.

use std::sync::{
  Arc,
  atomic::{AtomicUsize, Ordering},
};

use tracing_subscriber::{Layer, Registry, layer::Context};

struct CountEvents(Arc<AtomicUsize>);

impl Layer<Registry> for CountEvents {
  fn on_event(&self, _event: &tracing::Event<'_>, _ctx: Context<'_, Registry>) {
    self.0.fetch_add(1, Ordering::Relaxed);
  }
}

#[test]
fn devtools_layer_receives_events_after_rd_log_is_installed() {
  // SAFETY: this test binary is single-threaded (one test) and sets the env
  // vars before any other code reads them.
  unsafe {
    std::env::set_var("RD_LOG", "warn");
    std::env::remove_var("RD_LOG_OUTPUT");
  }
  let _guard = rolldown_tracing::try_init_tracing();
  assert!(!tracing::enabled!(tracing::Level::DEBUG), "the idle devtools layer enables nothing");

  let events = Arc::new(AtomicUsize::new(0));
  rolldown_tracing::set_devtools_layer(Box::new(CountEvents(Arc::clone(&events))));
  tracing::trace!(devtoolsAction = "test", "devtools event");
  assert_eq!(events.load(Ordering::Relaxed), 1);
}
