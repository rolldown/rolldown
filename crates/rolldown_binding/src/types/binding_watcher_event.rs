use napi_derive::napi;
use rolldown::BundleHandle;
use rolldown_watcher::WatchEvent;

use super::binding_outputs::to_binding_error;
use super::error::BindingError;
use super::js_callback_release::SharedJsCallbackRelease;
use crate::binding_watcher_bundler::BindingWatcherBundler;

enum WatcherEventInner {
  /// Bundle event (on_event): START, BUNDLE_START, BUNDLE_END, END, ERROR
  BundleEvent(WatchEvent, SharedJsCallbackRelease),
  /// File change event (on_change)
  Change { path: String, kind: String },
  /// Restart event (on_restart)
  Restart,
  /// Close event (on_close)
  Close,
}

#[napi]
pub struct BindingWatcherEvent {
  inner: WatcherEventInner,
}

impl BindingWatcherEvent {
  /// The result of a `BUNDLE_END` or `ERROR` event keeps a hold on `option_callbacks` while the
  /// result closes.
  pub fn from_watch_event(event: WatchEvent, option_callbacks: SharedJsCallbackRelease) -> Self {
    Self { inner: WatcherEventInner::BundleEvent(event, option_callbacks) }
  }

  pub fn from_change(path: String, kind: String) -> Self {
    Self { inner: WatcherEventInner::Change { path, kind } }
  }

  pub fn from_restart() -> Self {
    Self { inner: WatcherEventInner::Restart }
  }

  pub fn from_close() -> Self {
    Self { inner: WatcherEventInner::Close }
  }
}

#[napi]
impl BindingWatcherEvent {
  #[napi]
  pub fn event_kind(&self) -> &str {
    match &self.inner {
      WatcherEventInner::BundleEvent(..) => "event",
      WatcherEventInner::Change { .. } => "change",
      WatcherEventInner::Restart => "restart",
      WatcherEventInner::Close => "close",
    }
  }

  #[napi]
  pub fn bundle_event_kind(&self) -> &str {
    match &self.inner {
      WatcherEventInner::BundleEvent(event, _) => event.as_str(),
      _ => unreachable!("Expected BundleEvent"),
    }
  }

  /// The index of the watch task that produced this event, or `null` for events that are not tied
  /// to one task.
  #[napi]
  pub fn task_index(&self) -> Option<u32> {
    let index = match &self.inner {
      WatcherEventInner::BundleEvent(event, _) => match event {
        WatchEvent::BundleStart(data) => data.task_index.index(),
        WatchEvent::BundleEnd(data) => data.task_index.index(),
        WatchEvent::Error(data) => data.task_index.index(),
        WatchEvent::Start | WatchEvent::End => return None,
      },
      _ => return None,
    };
    u32::try_from(index).ok()
  }

  #[napi]
  pub fn bundle_end_data(&self) -> BindingBundleEndEventData {
    match &self.inner {
      WatcherEventInner::BundleEvent(WatchEvent::BundleEnd(data), option_callbacks) => {
        BindingBundleEndEventData {
          output: data.output.clone(),
          duration: data.duration,
          result: data.bundle_handle.clone(),
          option_callbacks: option_callbacks.clone(),
        }
      }
      _ => unreachable!("Expected BundleEvent::BundleEnd"),
    }
  }

  #[napi]
  pub fn bundle_error_data(&self) -> BindingBundleErrorEventData {
    match &self.inner {
      WatcherEventInner::BundleEvent(WatchEvent::Error(data), option_callbacks) => {
        BindingBundleErrorEventData {
          error: data
            .diagnostics
            .iter()
            .map(|diagnostic| to_binding_error(diagnostic, data.cwd.clone()))
            .collect(),
          result: data.bundle_handle.clone(),
          option_callbacks: option_callbacks.clone(),
        }
      }
      _ => unreachable!("Expected BundleEvent::Error"),
    }
  }

  #[napi]
  pub fn watch_change_data(&self) -> BindingWatcherChangeData {
    match &self.inner {
      WatcherEventInner::Change { path, kind } => {
        BindingWatcherChangeData { path: path.clone(), kind: kind.clone() }
      }
      _ => unreachable!("Expected Change event"),
    }
  }
}

#[napi]
pub struct BindingWatcherChangeData {
  pub path: String,
  pub kind: String,
}

#[napi]
pub struct BindingBundleEndEventData {
  pub output: String,
  pub duration: u32,
  result: BundleHandle,
  option_callbacks: SharedJsCallbackRelease,
}

#[napi]
impl BindingBundleEndEventData {
  #[napi(getter)]
  pub fn result(&self) -> BindingWatcherBundler {
    BindingWatcherBundler::new(self.result.clone(), self.option_callbacks.clone())
  }
}

#[napi]
pub struct BindingBundleErrorEventData {
  error: Vec<BindingError>,
  result: BundleHandle,
  option_callbacks: SharedJsCallbackRelease,
}

#[napi]
impl BindingBundleErrorEventData {
  #[napi(getter)]
  pub fn result(&self) -> BindingWatcherBundler {
    BindingWatcherBundler::new(self.result.clone(), self.option_callbacks.clone())
  }

  #[napi(getter)]
  pub fn error(&mut self) -> Vec<BindingError> {
    std::mem::take(&mut self.error)
  }
}
