use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use notify::{Event, Result as NotifyResult, Watcher as NotifyWatcherTrait};
use rolldown_common::WatcherChangeKind::{Create, Delete, Update};
use rolldown_error::{BuildResult, ResultExt};
use rolldown_utils::indexmap::FxIndexMap;

use super::{NotifyEventHandlerAdapter, NotifyPathsMutAdapter, PathsMut, WatcherBackend};
use crate::{FsEvent, FsEventHandler};

pub(super) struct DebouncedNotifyWatcher<W: NotifyWatcherTrait>(W);

impl<W: NotifyWatcherTrait> DebouncedNotifyWatcher<W> {
  pub(super) fn new<T: FsEventHandler>(
    delay: Duration,
    adapter: NotifyEventHandlerAdapter<T>,
    notify_config: notify::Config,
  ) -> BuildResult<Self> {
    let (tx, rx) = mpsc::channel();
    let watcher = W::new(move |ev| _ = tx.send(ev), notify_config).map_err_to_unhandleable()?;
    std::thread::Builder::new()
      .name("rolldown-fs-debouncer".into())
      .spawn(move || run_debouncer(delay, &rx, adapter))
      .map_err_to_unhandleable()?;
    Ok(Self(watcher))
  }
}

impl<W: NotifyWatcherTrait + Send> WatcherBackend for DebouncedNotifyWatcher<W> {
  fn paths_mut(&mut self) -> Box<dyn PathsMut + '_> {
    Box::new(NotifyPathsMutAdapter::new(self.0.paths_mut()))
  }
}

// See internal-docs/watch-mode/implementation.md
fn run_debouncer<T: FsEventHandler>(
  delay: Duration,
  rx: &mpsc::Receiver<NotifyResult<Event>>,
  NotifyEventHandlerAdapter { mut handler, filter }: NotifyEventHandlerAdapter<T>,
) {
  let (mut raw, mut deadline) = (Vec::new(), None::<Instant>);
  loop {
    let msg = match deadline {
      None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
      Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
    };
    let disconnected = matches!(msg, Err(RecvTimeoutError::Disconnected));
    match msg {
      // Reads never arm the timer (IN_OPEN on Linux); other kinds are disk-checked at flush.
      Ok(Ok(event)) if !matches!(event.kind, notify::EventKind::Access(_)) => {
        raw.push(event);
        deadline.get_or_insert_with(|| Instant::now() + delay);
      }
      Ok(Err(error)) => tracing::error!("notify error: {error:?}"),
      _ => {}
    }
    if disconnected || deadline.is_some_and(|d| d <= Instant::now()) {
      deadline = None;
      let mut mapped = Vec::new();
      for event in raw.drain(..) {
        super::event_map::map_notify_event(event, filter.as_deref(), &mut mapped);
      }
      let mut pending = FxIndexMap::default();
      for FsEvent { path, kind } in mapped {
        match (pending.get(&path).copied(), kind) {
          (Some(Create), Update) => {}
          (Some(Delete), Create) => _ = pending.insert(path, Update),
          _ => _ = pending.insert(path, kind),
        }
      }
      if !pending.is_empty() {
        handler.handle_events(pending.into_iter().map(|(p, k)| FsEvent::new(p, k)).collect());
      }
    }
    if disconnected {
      break;
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{fs, path::PathBuf, sync::mpsc, thread, time::Duration};

  use notify::{
    Error, Event, EventKind,
    event::{AccessKind, CreateKind, DataChange, ModifyKind, RemoveKind},
  };
  use rolldown_common::WatcherChangeKind::{Create, Delete, Update};

  use super::{NotifyEventHandlerAdapter, run_debouncer};
  use crate::{FsEvent, FsEventHandler, FsWatcher, FsWatcherConfig};

  struct ChannelHandler(mpsc::Sender<Vec<FsEvent>>);

  impl FsEventHandler for ChannelHandler {
    fn handle_events(&mut self, events: Vec<FsEvent>) {
      _ = self.0.send(events);
    }
  }

  fn notify_event(kind: EventKind, path: PathBuf) -> Event {
    let mut event = Event::new(kind);
    event.paths = vec![path];
    event
  }

  #[test]
  fn coalesces_rapid_events_and_flushes_after_delay() {
    let dir =
      std::env::temp_dir().join(format!("rolldown_debounce_coalesce_{}", std::process::id()));
    _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.js");
    let b = dir.join("b.js");
    let c = dir.join("c.js");
    let d = dir.join("d.js");
    fs::write(&a, "1").unwrap();
    fs::write(&b, "1").unwrap();
    fs::write(&d, "1").unwrap();

    let (raw_tx, raw_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    let adapter = NotifyEventHandlerAdapter { handler: ChannelHandler(out_tx), filter: None };
    let handle = thread::spawn(move || run_debouncer(Duration::from_millis(30), &raw_rx, adapter));

    // Rapid burst: 50 updates to a.js, Create+Update on b.js, Create+Delete on c.js (Delete wins),
    // Delete+Create on d.js (becomes Update), plus ignored Access event and an Error.
    for _ in 0..50 {
      raw_tx
        .send(Ok(notify_event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), a.clone())))
        .unwrap();
    }
    raw_tx.send(Ok(notify_event(EventKind::Create(CreateKind::File), b.clone()))).unwrap();
    raw_tx
      .send(Ok(notify_event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), b.clone())))
      .unwrap();
    fs::write(&c, "tmp").unwrap();
    raw_tx.send(Ok(notify_event(EventKind::Create(CreateKind::File), c.clone()))).unwrap();
    fs::remove_file(&c).unwrap();
    raw_tx.send(Ok(notify_event(EventKind::Remove(RemoveKind::File), c.clone()))).unwrap();
    raw_tx.send(Ok(notify_event(EventKind::Remove(RemoveKind::File), d.clone()))).unwrap();
    raw_tx.send(Ok(notify_event(EventKind::Create(CreateKind::File), d.clone()))).unwrap();
    raw_tx.send(Ok(notify_event(EventKind::Access(AccessKind::Read), a.clone()))).unwrap();
    raw_tx.send(Err(Error::generic("synthetic notify error"))).unwrap();

    let batch = out_rx.recv_timeout(Duration::from_secs(2)).expect("debounced batch");
    assert_eq!(
      batch,
      vec![
        FsEvent::new(a, Update),
        FsEvent::new(b, Create),
        FsEvent::new(c, Delete),
        FsEvent::new(d, Update),
      ]
    );
    assert!(
      out_rx.recv_timeout(Duration::from_millis(80)).is_err(),
      "burst must coalesce into a single batch"
    );

    drop(raw_tx);
    handle.join().unwrap();
    _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn flushes_pending_events_immediately_on_shutdown() {
    let dir =
      std::env::temp_dir().join(format!("rolldown_debounce_shutdown_{}", std::process::id()));
    _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.js");
    fs::write(&a, "1").unwrap();

    let (raw_tx, raw_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    let adapter = NotifyEventHandlerAdapter { handler: ChannelHandler(out_tx), filter: None };
    let handle = thread::spawn(move || run_debouncer(Duration::from_secs(60), &raw_rx, adapter));

    raw_tx
      .send(Ok(notify_event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), a.clone())))
      .unwrap();
    drop(raw_tx);

    let batch = out_rx
      .recv_timeout(Duration::from_secs(1))
      .expect("pending event must flush immediately on shutdown");
    assert_eq!(batch, vec![FsEvent::new(a, Update)]);
    handle.join().unwrap();
    _ = fs::remove_dir_all(&dir);
  }

  #[cfg(target_os = "linux")]
  fn debouncer_voluntary_csw() -> Option<u64> {
    let mut found = false;
    let mut total = 0;
    for entry in fs::read_dir("/proc/self/task").ok()?.flatten() {
      let Ok(comm) = fs::read_to_string(entry.path().join("comm")) else {
        continue;
      };
      if comm.trim() == "rolldown-fs-deb" {
        let Ok(status) = fs::read_to_string(entry.path().join("status")) else {
          continue;
        };
        for line in status.lines() {
          if let Some(val) = line.strip_prefix("voluntary_ctxt_switches:") {
            total += val.trim().parse::<u64>().ok()?;
            found = true;
          }
        }
      }
    }
    found.then_some(total)
  }

  #[test]
  fn flushes_within_delay_under_continuous_stream() {
    let dir = std::env::temp_dir().join(format!("rolldown_debounce_stream_{}", std::process::id()));
    _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.js");
    fs::write(&a, "1").unwrap();

    let (raw_tx, raw_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    let adapter = NotifyEventHandlerAdapter { handler: ChannelHandler(out_tx), filter: None };
    let handle = thread::spawn(move || run_debouncer(Duration::from_millis(20), &raw_rx, adapter));

    let a_for_sender = a.clone();
    let sender = thread::spawn(move || {
      for _ in 0..16 {
        raw_tx
          .send(Ok(notify_event(
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            a_for_sender.clone(),
          )))
          .unwrap();
        thread::sleep(Duration::from_millis(5));
      }
    });

    let batch = out_rx
      .recv_timeout(Duration::from_millis(80))
      .expect("continuous event stream must not starve delivery");
    assert_eq!(batch, vec![FsEvent::new(a, Update)]);

    sender.join().unwrap();
    handle.join().unwrap();
    _ = fs::remove_dir_all(&dir);
  }

  #[cfg(not(windows))]
  #[test]
  fn idle_watcher_blocks_without_polling_and_wakes_on_change() {
    let dir = std::env::temp_dir().join(format!("rolldown_debounce_idle_{}", std::process::id()));
    _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("entry.js");
    fs::write(&file, "export const x = 1;\n").unwrap();

    let (tx, rx) = mpsc::channel();
    let config = FsWatcherConfig {
      use_debounce: true,
      debounce_delay: 10,
      cwd: dir.clone(),
      ..FsWatcherConfig::default()
    };
    let mut watcher = FsWatcher::new(ChannelHandler(tx), &config).unwrap();
    watcher.watch_paths([&file], |_| true).unwrap();

    // Let startup settle, then stay idle and confirm zero timer wakeups on Linux.
    thread::sleep(Duration::from_millis(50));
    #[cfg(target_os = "linux")]
    let before = debouncer_voluntary_csw().expect("debouncer thread must exist");
    thread::sleep(Duration::from_millis(300));
    #[cfg(target_os = "linux")]
    {
      let after = debouncer_voluntary_csw().expect("debouncer thread must exist");
      assert_eq!(after - before, 0, "idle debouncer must not wake on timer ticks");
    }

    // Confirm the blocked debouncer wakes immediately on a real file edit.
    fs::write(&file, "export const x = 2;\n").unwrap();
    let events =
      rx.recv_timeout(Duration::from_secs(2)).expect("debouncer must wake on file change");
    assert!(events.iter().any(|event| event.path == file));

    drop(watcher);
    _ = fs::remove_dir_all(&dir);
  }
}
