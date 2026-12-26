use rolldown_common::WatcherFileWatcherOptions;
use rolldown_utils::pattern_filter::StringOrRegex;

#[derive(Debug, Default)]
pub struct DevWatchOptions {
  /// Whether to watch for filesystem changes. Defaults to `true`.
  /// Initial and explicit builds are available when watching is disabled.
  pub enabled: Option<bool>,
  /// If `true`, files are not written to disk.
  pub skip_write: bool,
  /// Filesystem watcher settings. Debounced events are enabled by default in dev mode.
  pub watcher: Option<WatcherFileWatcherOptions>,
  /// Filter to limit which discovered files are registered with the file watcher.
  /// Strings are treated as glob patterns.
  pub include: Option<Vec<StringOrRegex>>,
  /// Filter to prevent discovered files from being registered with the file watcher.
  /// Strings are treated as glob patterns.
  pub exclude: Option<Vec<StringOrRegex>>,
}
