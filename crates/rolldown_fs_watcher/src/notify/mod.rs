mod debounced;
mod event_map;
mod immediate;
mod noop;

use std::{
  path::{Path, PathBuf},
  sync::Arc,
};

use notify::{Event, RecursiveMode, TargetMode, WatchMode, Watcher};
use notify_debouncer_full::{RecommendedCache, new_debouncer_opt};
use rolldown_common::WatcherChangeKind;
use rolldown_error::{BuildResult, ResultExt};
use rustc_hash::FxHashMap;

use crate::{FsEventHandler, FsWatcherConfig, filter::IgnoreFilter, watcher::WatchedPaths};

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
  watched_paths: WatchedPaths,
) -> BuildResult<Box<dyn WatcherBackend>> {
  if !config.enabled {
    return Ok(Box::new(noop::NoopWatcher));
  }

  let notify_config = config.to_notify_config(filter.clone());
  let adapter = NotifyEventHandlerAdapter { handler: event_handler, filter, watched_paths };
  Ok(match (config.use_polling, config.use_debounce) {
    (true, false) => Box::new(immediate::NotifyWatcher(
      ::notify::PollWatcher::new(adapter, notify_config).map_err_to_unhandleable()?,
    )),
    (true, true) => Box::new(debounced::DebouncedNotifyWatcher(
      new_debouncer_opt::<_, ::notify::PollWatcher, RecommendedCache>(
        config.debounce_delay_duration(),
        config.debounce_tick_rate(),
        adapter,
        RecommendedCache::new(),
        notify_config,
      )
      .map_err_to_unhandleable()?,
    )),
    (false, false) => Box::new(immediate::NotifyWatcher(
      ::notify::RecommendedWatcher::new(adapter, notify_config).map_err_to_unhandleable()?,
    )),
    (false, true) => Box::new(debounced::DebouncedNotifyWatcher(
      new_debouncer_opt::<_, ::notify::RecommendedWatcher, RecommendedCache>(
        config.debounce_delay_duration(),
        config.debounce_tick_rate(),
        adapter,
        RecommendedCache::new(),
        notify_config,
      )
      .map_err_to_unhandleable()?,
    )),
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
  watched_paths: WatchedPaths,
}

impl<T: FsEventHandler> NotifyEventHandlerAdapter<T> {
  fn deliver(&mut self, notify_events: impl IntoIterator<Item = Event>) {
    let mut events = Vec::new();
    let mut needs_rescan = false;
    for notify_event in notify_events {
      if notify_event.need_rescan() {
        needs_rescan = true;
      } else {
        event_map::map_notify_event(notify_event, self.filter.as_deref(), &mut events);
      }
    }
    if needs_rescan {
      // Bundled dev keeps the last kind for a path. Every kind but `Delete` was just checked
      // against the disk, so the rescan skips a path whose last kind is one of those and follows
      // a `Delete` with its `stat`.
      let last_kinds: FxHashMap<PathBuf, WatcherChangeKind> =
        events.iter().map(|event| (event.path.clone(), event.kind)).collect();
      // Cloned so the `stat` calls run without the lock that `FsWatcher::watch_paths` takes.
      let watched_paths = self.watched_paths.lock().expect("watched paths lock poisoned").clone();
      event_map::map_rescan(
        watched_paths.into_iter().filter(|path| {
          last_kinds.get(path).is_none_or(|kind| *kind == WatcherChangeKind::Delete)
        }),
        &mut events,
      );
    }
    if !events.is_empty() {
      self.handler.handle_events(events);
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{
    sync::{Arc, Mutex},
    time::Instant,
  };

  use notify::{
    Event, EventKind,
    event::{CreateKind, DataChange, Flag, ModifyKind, RemoveKind},
  };
  use notify_debouncer_full::{DebounceEventHandler, DebouncedEvent};
  use rolldown_common::WatcherChangeKind;
  use rustc_hash::FxHashSet;

  use super::NotifyEventHandlerAdapter;
  use crate::{FsEvent, FsEventHandler};

  #[derive(Default)]
  struct RecordingHandler(Vec<FsEvent>);

  impl FsEventHandler for RecordingHandler {
    fn handle_events(&mut self, events: Vec<FsEvent>) {
      self.0.extend(events);
    }
  }

  #[test]
  fn rescan_reports_watched_paths() {
    let missing = std::env::temp_dir().join(format!("rolldown_rescan_{}.js", std::process::id()));
    let adapter = || NotifyEventHandlerAdapter {
      handler: RecordingHandler::default(),
      filter: None,
      watched_paths: Arc::new(Mutex::new(FxHashSet::from_iter([missing.clone()]))),
    };
    // What rolldown-notify sends for an inotify queue overflow.
    let rescan = || Event::new(EventKind::Other).set_flag(Flag::Rescan);
    let expected = [FsEvent::new(missing.clone(), WatcherChangeKind::Delete)];

    let mut immediate = adapter();
    ::notify::EventHandler::handle_event(&mut immediate, Ok(rescan()));
    assert_eq!(immediate.handler.0, expected);

    let edited = std::env::temp_dir().join(format!("rolldown_edited_{}.js", std::process::id()));
    std::fs::write(&edited, "").unwrap();
    let edit =
      Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any))).add_path(edited.clone());
    let mut debounced = adapter();
    DebounceEventHandler::handle_event(
      &mut debounced,
      Ok(vec![
        DebouncedEvent::new(edit, Instant::now()),
        DebouncedEvent::new(rescan(), Instant::now()),
      ]),
    );
    std::fs::remove_file(&edited).unwrap();
    assert_eq!(
      debounced.handler.0,
      [FsEvent::new(edited, WatcherChangeKind::Update), expected[0].clone()]
    );
  }

  /// Dev keeps the last kind reported for a path, so the rescan's `Update` must not come after a
  /// `Create` from the same batch.
  #[test]
  fn backend_kind_wins_over_rescan() {
    let created = std::env::temp_dir().join(format!("rolldown_created_{}.js", std::process::id()));
    std::fs::write(&created, "").unwrap();
    let mut debounced = NotifyEventHandlerAdapter {
      handler: RecordingHandler::default(),
      filter: None,
      watched_paths: Arc::new(Mutex::new(FxHashSet::from_iter([created.clone()]))),
    };
    let create = Event::new(EventKind::Create(CreateKind::File)).add_path(created.clone());
    let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
    DebounceEventHandler::handle_event(
      &mut debounced,
      Ok(vec![
        DebouncedEvent::new(create, Instant::now()),
        DebouncedEvent::new(rescan, Instant::now()),
      ]),
    );
    std::fs::remove_file(&created).unwrap();
    assert_eq!(debounced.handler.0.last(), Some(&FsEvent::new(created, WatcherChangeKind::Create)));
  }

  /// A backend `Remove` is not checked against the disk: a save that replaces the file can lose
  /// the `Create` in the overflow, and the file is back by the time the rescan runs.
  #[test]
  fn rescan_wins_over_backend_delete() {
    let replaced =
      std::env::temp_dir().join(format!("rolldown_replaced_{}.js", std::process::id()));
    std::fs::write(&replaced, "").unwrap();
    let mut debounced = NotifyEventHandlerAdapter {
      handler: RecordingHandler::default(),
      filter: None,
      watched_paths: Arc::new(Mutex::new(FxHashSet::from_iter([replaced.clone()]))),
    };
    let edit =
      Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any))).add_path(replaced.clone());
    let remove = Event::new(EventKind::Remove(RemoveKind::File)).add_path(replaced.clone());
    let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
    DebounceEventHandler::handle_event(
      &mut debounced,
      Ok(vec![
        DebouncedEvent::new(edit, Instant::now()),
        DebouncedEvent::new(remove, Instant::now()),
        DebouncedEvent::new(rescan, Instant::now()),
      ]),
    );
    std::fs::remove_file(&replaced).unwrap();
    assert_eq!(
      debounced.handler.0.last(),
      Some(&FsEvent::new(replaced, WatcherChangeKind::Update))
    );
  }
}
