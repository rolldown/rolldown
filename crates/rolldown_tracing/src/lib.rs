/// Some guidelines for tracing:
/// - Using `RD_LOG=trace` to enable tracing or other values for more specific tracing.
///   - See  https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#example-syntax for more syntax details.
///   - https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#directives
/// - Using `RD_LOG=trace RD_LOG_OUTPUT=chrome-json` to collect tracing events into a json file.
///   - Using `RD_LOG_OUTPUT_STYLE=async` to record traces as a group of asynchronous operations.
///   - Requires building with the `chrome-tracing` feature, which is enabled for profile
///     builds but disabled in release builds to keep the shipped binary smaller.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::{any::Any, str::FromStr};

use tracing::{Metadata, subscriber::Interest};
#[cfg(feature = "chrome-tracing")]
use tracing_chrome::ChromeLayerBuilder;
#[cfg(feature = "chrome-tracing")]
use tracing_chrome::TraceStyle;
use tracing_subscriber::{
  Layer, Registry,
  filter::{FilterExt as _, LevelFilter, Targets, filter_fn},
  fmt::{self, format::FmtSpan},
  layer::{Context, Filter},
  prelude::*,
  reload,
};

static LOG_ENV_NAME: &str = "RD_LOG";
static LOG_OUTPUT_ENV_NAME: &str = "RD_LOG_OUTPUT";

pub type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;
type Guard = Box<dyn Any + Send>;

/// The process-wide subscriber, shared by the `RD_LOG` output and devtools.
struct GlobalSubscriber {
  devtools_layer: reload::Handle<Option<BoxedLayer>, Registry>,
  guard: Mutex<Option<Guard>>,
}

static GLOBAL_SUBSCRIBER: OnceLock<GlobalSubscriber> = OnceLock::new();
static IS_DEVTOOLS_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn try_init_tracing() -> Option<Guard> {
  // tracing will slow down the bundling process, so we only enable it when `LOG` is set.
  std::env::var(LOG_ENV_NAME).ok()?;
  GLOBAL_SUBSCRIBER.get_or_init(install).guard.lock().ok()?.take()
}

pub fn set_devtools_layer(layer: BoxedLayer) {
  let subscriber = GLOBAL_SUBSCRIBER.get_or_init(install);
  // Set before `modify`, which rebuilds the interest cache.
  IS_DEVTOOLS_ENABLED.store(true, Ordering::Relaxed);
  let _ = subscriber.devtools_layer.modify(|slot| *slot = Some(layer));
}

fn install() -> GlobalSubscriber {
  let (rd_log_layer, guard) = create_rd_log_layer();
  let (devtools_layer, devtools_layer_handle) = reload::Layer::new(None);
  let mut layers = Vec::from_iter(rd_log_layer);
  layers.push(devtools_layer.with_filter(DevtoolsGate).boxed());
  match tracing_subscriber::registry().with(layers).try_init() {
    Ok(()) => tracing::debug!("Tracing initialized"),
    Err(error) => report_tracing_init_failure(&error.to_string()),
  }
  GlobalSubscriber { devtools_layer: devtools_layer_handle, guard: Mutex::new(guard) }
}

/// Keeps the devtools layer off until `set_devtools_layer`.
struct DevtoolsGate;

impl<S> Filter<S> for DevtoolsGate {
  fn enabled(&self, _metadata: &Metadata<'_>, _cx: &Context<'_, S>) -> bool {
    IS_DEVTOOLS_ENABLED.load(Ordering::Relaxed)
  }

  fn callsite_enabled(&self, _metadata: &'static Metadata<'static>) -> Interest {
    if IS_DEVTOOLS_ENABLED.load(Ordering::Relaxed) { Interest::always() } else { Interest::never() }
  }

  fn max_level_hint(&self) -> Option<LevelFilter> {
    if IS_DEVTOOLS_ENABLED.load(Ordering::Relaxed) { None } else { Some(LevelFilter::OFF) }
  }
}

fn create_rd_log_layer() -> (Option<BoxedLayer>, Option<Guard>) {
  let Ok(env_var) = std::env::var(LOG_ENV_NAME) else {
    return (None, None);
  };

  let output_mode = std::env::var(LOG_OUTPUT_ENV_NAME).unwrap_or_else(|_| "stdout".to_string());
  let targets = match Targets::from_str(&env_var) {
    Ok(targets) => targets,
    Err(error) => {
      report_tracing_init_failure(&format!("invalid `{LOG_ENV_NAME}` filter: {error}"));
      return (None, None);
    }
  };

  // Remove events that have `devtoolsAction` field, as those events are only for devtools.
  let filter = targets.and(filter_fn(|metadata| {
    !(metadata.is_event() && metadata.fields().field("devtoolsAction").is_some())
  }));
  let readable_layer =
    || fmt::layer().pretty().with_span_events(FmtSpan::NONE).with_level(true).with_target(false);

  match output_mode.as_str() {
    "chrome-json" | "chrome-json-threaded" => {
      #[cfg(feature = "chrome-tracing")]
      {
        let trace_style =
          if output_mode == "chrome-json" { TraceStyle::Async } else { TraceStyle::Threaded };
        let (chrome_layer, guard) =
          ChromeLayerBuilder::new().trace_style(trace_style).include_args(true).build();
        (Some(chrome_layer.with_filter(filter).boxed()), Some(Box::new(guard)))
      }
      #[cfg(not(feature = "chrome-tracing"))]
      {
        #![expect(clippy::print_stderr, reason = "Warn before tracing is initialized")]
        eprintln!(
          "`RD_LOG_OUTPUT={output_mode}` requires building with the `chrome-tracing` feature, \
           which is disabled in release builds. Falling back to readable stdout output. \
           Build a profile binary (`pnpm build-binding:profile`) to enable chrome tracing."
        );
        (Some(readable_layer().with_filter(filter).boxed()), None)
      }
    }
    "json" => {
      report_tracing_init_failure(
        "`RD_LOG_OUTPUT=json` is not implemented; falling back to readable output",
      );
      (Some(readable_layer().with_filter(filter).boxed()), None)
    }
    "readable" => (Some(readable_layer().with_filter(filter).boxed()), None),
    _ => {
      let layer = fmt::layer().pretty().with_span_events(FmtSpan::CLOSE | FmtSpan::ENTER);
      (Some(layer.with_filter(filter).boxed()), None)
    }
  }
}

#[expect(
  clippy::print_stderr,
  reason = "tracing is unavailable for reporting its own init failure"
)]
fn report_tracing_init_failure(message: &str) {
  eprintln!("Rolldown tracing disabled: {message}");
}
