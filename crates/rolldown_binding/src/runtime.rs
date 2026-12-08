use std::num::NonZeroUsize;

pub fn worker_threads() -> usize {
  // Calling Builder::worker_threads overrides Tokio's environment handling, so honor its
  // setting explicitly. The Rolldown-specific setting takes precedence.
  ["ROLLDOWN_WORKER_THREADS", "TOKIO_WORKER_THREADS"]
    .into_iter()
    .find_map(|name| std::env::var(name).ok().and_then(|value| parse_thread_count(&value)))
    // Tokio's default: one worker per CPU this process can use, after CPU affinity and quotas.
    .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, NonZeroUsize::get))
}

fn parse_thread_count(value: &str) -> Option<usize> {
  value.parse::<NonZeroUsize>().ok().map(NonZeroUsize::get)
}

#[cfg(test)]
mod tests {
  use super::parse_thread_count;

  #[test]
  fn rejects_invalid_thread_counts() {
    for value in ["", "0", "-1", "invalid", "1.5", "999999999999999999999999999999"] {
      assert_eq!(parse_thread_count(value), None, "{value}");
    }
    assert_eq!(parse_thread_count("1"), Some(1));
    assert_eq!(parse_thread_count("2"), Some(2));
  }
}
