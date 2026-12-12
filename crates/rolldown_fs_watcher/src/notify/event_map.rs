use std::{
  fs, io,
  path::{Path, PathBuf},
};

use notify::{
  Event as NotifyEvent, EventKind,
  event::{MetadataKind, ModifyKind, RenameMode},
};
use rolldown_common::WatcherChangeKind;
use walkdir::WalkDir;

use crate::{FsEvent, filter::IgnoreFilter};

/// Files only, like chokidar's `add`/`change`/`unlink`; the table is in "Notify Event Mapping" of
/// `internal-docs/watch-mode/implementation.md`.
pub fn map_notify_event(
  event: NotifyEvent,
  filter: Option<&IgnoreFilter>,
  events: &mut Vec<FsEvent>,
) {
  match event.kind {
    // FSEvents and kqueue do not tell the side of a rename; the disk does.
    EventKind::Create(_)
    | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any | RenameMode::Other)) => {
      for path in event.paths {
        push_present(path, WatcherChangeKind::Create, filter, events);
      }
    }
    EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
      events
        .extend(event.paths.into_iter().map(|path| FsEvent::new(path, WatcherChangeKind::Delete)));
    }
    EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
      // `[from_path, to_path]`, extra paths are ignored.
      let mut paths = event.paths.into_iter();
      if let Some(from) = paths.next() {
        events.push(FsEvent::new(from, WatcherChangeKind::Delete));
      }
      if let Some(to) = paths.next() {
        push_present(to, WatcherChangeKind::Create, filter, events);
      }
    }
    // A write can show as metadata only: `touch` everywhere, every write with polling.
    EventKind::Modify(ModifyKind::Metadata(kind))
      if !matches!(kind, MetadataKind::Any | MetadataKind::WriteTime) => {}
    EventKind::Modify(_) => {
      for path in event.paths {
        push_present(path, WatcherChangeKind::Update, filter, events);
      }
    }
    // `Access` too: reading a watched file is not a change, and would loop on Linux (`IN_OPEN`).
    _ => {}
  }
}

/// notify asks for a rescan after it lost events, e.g. on an inotify queue overflow. Each watched
/// path is checked with one `stat` and no directory walk: opening a watched directory queues
/// `IN_OPEN` events on the queue that just overflowed.
pub fn map_rescan(watched_paths: impl IntoIterator<Item = PathBuf>, events: &mut Vec<FsEvent>) {
  for path in watched_paths {
    push_present(path, WatcherChangeKind::Update, None, events);
  }
}

fn push_present(
  path: PathBuf,
  kind: WatcherChangeKind,
  filter: Option<&IgnoreFilter>,
  events: &mut Vec<FsEvent>,
) {
  match fs::symlink_metadata(&path) {
    // No backend reports the files of a directory that appears, e.g. one moved in.
    Ok(metadata) if metadata.is_dir() => {
      if kind == WatcherChangeKind::Create {
        push_files_below(&path, filter, events);
      }
    }
    // FSEvents repeats earlier flags of a path, and names both sides of a rename `Name(Any)`.
    Err(error) if error.kind() == io::ErrorKind::NotFound => {
      events.push(FsEvent::new(path, WatcherChangeKind::Delete));
    }
    _ => events.push(FsEvent::new(path, kind)),
  }
}

fn push_files_below(dir: &Path, filter: Option<&IgnoreFilter>, events: &mut Vec<FsEvent>) {
  let files = WalkDir::new(dir)
    .into_iter()
    .filter_entry(|entry| {
      entry.depth() == 0
        || !filter.is_some_and(|filter| filter.is_ignored(entry.path(), entry.file_type().into()))
    })
    .filter_map(Result::ok)
    .filter(|entry| !entry.file_type().is_dir())
    .map(|entry| FsEvent::new(entry.into_path(), WatcherChangeKind::Create));
  events.extend(files);
}

#[cfg(all(test, not(windows)))]
mod tests {
  use std::{
    fs,
    path::{Path, PathBuf},
  };

  use notify::{
    Event as NotifyEvent, EventKind,
    event::{AccessKind, CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind, RenameMode},
  };
  use rolldown_common::WatcherChangeKind::{self, Create, Delete, Update};

  use rolldown_utils::pattern_filter::StringOrRegex;

  use super::{map_notify_event, map_rescan};
  use crate::{FsEvent, filter::IgnoreFilter};

  struct Fixture(PathBuf);

  impl Fixture {
    fn new(name: &str) -> Self {
      let dir =
        std::env::temp_dir().join(format!("rolldown_fs_watcher_{}_{name}", std::process::id()));
      let _ = fs::remove_dir_all(&dir);
      fs::create_dir_all(dir.join("nested/empty")).unwrap();
      fs::write(dir.join("a.js"), "").unwrap();
      fs::write(dir.join("nested/b.js"), "").unwrap();
      Self(dir)
    }

    fn path(&self, path: &str) -> PathBuf {
      self.0.join(path)
    }
  }

  impl Drop for Fixture {
    fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
    }
  }

  fn map(kind: EventKind, paths: &[&Path]) -> Vec<(PathBuf, WatcherChangeKind)> {
    let mut event = NotifyEvent::new(kind);
    event.paths = paths.iter().map(|path| path.to_path_buf()).collect();
    let mut events = Vec::new();
    map_notify_event(event, None, &mut events);
    events.sort_by(|a, b| a.path.cmp(&b.path));
    events.into_iter().map(|FsEvent { path, kind }| (path, kind)).collect()
  }

  #[test]
  fn file_events() {
    let fixture = Fixture::new("file_events");
    let a = fixture.path("a.js");
    assert_eq!(map(EventKind::Create(CreateKind::File), &[&a]), [(a.clone(), Create)]);
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Data(DataChange::Content)), &[&a]),
      [(a.clone(), Update)]
    );
    assert_eq!(map(EventKind::Remove(RemoveKind::File), &[&a]), [(a.clone(), Delete)]);
    assert_eq!(map(EventKind::Access(AccessKind::Read), &[&a]), []);
    assert_eq!(map(EventKind::Any, &[&a]), []);
  }

  #[test]
  fn rename_events() {
    let fixture = Fixture::new("rename_events");
    let (old, new) = (fixture.path("old.js"), fixture.path("a.js"));
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Name(RenameMode::From)), &[&old]),
      [(old.clone(), Delete)]
    );
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Name(RenameMode::To)), &[&new]),
      [(new.clone(), Create)]
    );
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Name(RenameMode::Both)), &[&old, &new]),
      [(new.clone(), Create), (old.clone(), Delete)]
    );
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Name(RenameMode::Both)), &[&old]),
      [(old.clone(), Delete)]
    );
    // FSEvents reports both sides of a rename as `Any`; the disk tells them apart.
    assert_eq!(map(EventKind::Modify(ModifyKind::Name(RenameMode::Any)), &[&old]), [(old, Delete)]);
    assert_eq!(map(EventKind::Modify(ModifyKind::Name(RenameMode::Any)), &[&new]), [(new, Create)]);
  }

  #[test]
  fn missing_path_events() {
    let fixture = Fixture::new("missing_path_events");
    let missing = fixture.path("missing.js");
    assert_eq!(map(EventKind::Create(CreateKind::File), &[&missing]), [(missing.clone(), Delete)]);
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Data(DataChange::Content)), &[&missing]),
      [(missing, Delete)]
    );
  }

  #[test]
  fn metadata_events() {
    let fixture = Fixture::new("metadata_events");
    let a = fixture.path("a.js");
    for kind in [MetadataKind::Any, MetadataKind::WriteTime] {
      assert_eq!(map(EventKind::Modify(ModifyKind::Metadata(kind)), &[&a]), [(a.clone(), Update)]);
    }
    for kind in [
      MetadataKind::AccessTime,
      MetadataKind::Permissions,
      MetadataKind::Ownership,
      MetadataKind::Extended,
      MetadataKind::Other,
    ] {
      assert_eq!(map(EventKind::Modify(ModifyKind::Metadata(kind)), &[&a]), []);
    }
  }

  #[test]
  fn directory_events_skip_ignored_files() {
    let fixture = Fixture::new("directory_events_skip_ignored_files");
    let filter =
      IgnoreFilter::new(Some(&[StringOrRegex::String("nested/**".to_string())]), &fixture.0)
        .unwrap()
        .unwrap();
    let mut event = NotifyEvent::new(EventKind::Create(CreateKind::Folder));
    event.paths = vec![fixture.0.clone()];
    let mut events = Vec::new();
    map_notify_event(event, Some(&filter), &mut events);
    assert_eq!(events, [FsEvent::new(fixture.path("a.js"), Create)]);
  }

  #[test]
  fn directory_events() {
    let fixture = Fixture::new("directory_events");
    let dir = fixture.0.clone();

    let files_below = [(fixture.path("a.js"), Create), (fixture.path("nested/b.js"), Create)];
    for kind in [
      EventKind::Create(CreateKind::Folder),
      EventKind::Modify(ModifyKind::Name(RenameMode::To)),
      EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
    ] {
      assert_eq!(map(kind, &[&dir]), files_below);
    }
    assert_eq!(map(EventKind::Create(CreateKind::Folder), &[&fixture.path("nested/empty")]), []);

    assert_eq!(map(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)), &[&dir]), []);
    assert_eq!(map(EventKind::Modify(ModifyKind::Data(DataChange::Content)), &[&dir]), []);

    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(map(EventKind::Remove(RemoveKind::Folder), &[&dir]), [(dir.clone(), Delete)]);
    assert_eq!(
      map(EventKind::Modify(ModifyKind::Name(RenameMode::From)), &[&dir]),
      [(dir, Delete)]
    );
  }

  #[test]
  fn rescan_checks_watched_paths() {
    let fixture = Fixture::new("rescan_checks_watched_paths");
    let (file, missing, dir) =
      (fixture.path("a.js"), fixture.path("gone.js"), fixture.path("nested"));
    let mut events = Vec::new();
    map_rescan([file.clone(), missing.clone(), dir], &mut events);
    events.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(events, [FsEvent::new(file, Update), FsEvent::new(missing, Delete)]);
  }
}
