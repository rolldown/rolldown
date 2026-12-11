mod debounced;
mod event_map;
mod immediate;
mod noop;

use std::{path::Path, sync::Arc};

use notify::{Event, RecursiveMode, TargetMode, WatchMode, Watcher};
use rolldown_error::{BuildResult, ResultExt};

use crate::{FsEventHandler, FsWatcherConfig, filter::IgnoreFilter};

pub trait WatcherBackend: Send {
  fn paths_mut(&mut self) -> Box<dyn PathsMut + '_>;
}

pub trait PathsMut {
  fn add(&mut self, path: &Path) -> BuildResult<()>;

  fn commit(self: Box<Self>) -> BuildResult<()>;
}

pub fn create_backend<F: FsEventHandler>(
  event_handler: F,
  config: &FsWatcherConfig,
  filter: Option<Arc<IgnoreFilter>>,
) -> BuildResult<Box<dyn WatcherBackend>> {
  if !config.enabled {
    return Ok(Box::new(noop::NoopWatcher));
  }

  let adapter = NotifyEventHandlerAdapter { handler: event_handler, filter: filter.clone() };
  let notify_config = config.to_notify_config(filter);
  if config.use_polling {
    make_backend::<::notify::PollWatcher, _>(adapter, config, notify_config)
  } else {
    make_backend::<::notify::RecommendedWatcher, _>(adapter, config, notify_config)
  }
}

fn make_backend<W: Watcher + Send + 'static, F: FsEventHandler>(
  adapter: NotifyEventHandlerAdapter<F>,
  config: &FsWatcherConfig,
  notify_config: notify::Config,
) -> BuildResult<Box<dyn WatcherBackend>> {
  let delay = config.debounce_delay_duration();
  Ok(if config.use_debounce {
    Box::new(debounced::DebouncedNotifyWatcher::<W>::new(delay, adapter, notify_config)?)
  } else {
    Box::new(immediate::NotifyWatcher(W::new(adapter, notify_config).map_err_to_unhandleable()?))
  })
}

struct NotifyPathsMutAdapter<'me>(Box<dyn ::notify::PathsMut + 'me>);

impl<'me> NotifyPathsMutAdapter<'me> {
  pub(super) fn new(paths_mut: Box<dyn ::notify::PathsMut + 'me>) -> Self {
    Self(paths_mut)
  }
}

impl PathsMut for NotifyPathsMutAdapter<'_> {
  fn add(&mut self, path: &Path) -> BuildResult<()> {
    self
      .0
      .add(
        path,
        WatchMode { recursive_mode: RecursiveMode::Recursive, target_mode: TargetMode::TrackPath },
      )
      .map_err_to_unhandleable()
      .map_err(Into::into)
  }

  fn commit(self: Box<Self>) -> BuildResult<()> {
    self.0.commit().map_err_to_unhandleable().map_err(Into::into)
  }
}

struct NotifyEventHandlerAdapter<T> {
  handler: T,
  filter: Option<Arc<IgnoreFilter>>,
}

impl<T: FsEventHandler> NotifyEventHandlerAdapter<T> {
  fn deliver(&mut self, notify_event: Event) {
    let mut events = Vec::new();
    event_map::map_notify_event(notify_event, self.filter.as_deref(), &mut events);
    if !events.is_empty() {
      self.handler.handle_events(events);
    }
  }
}
