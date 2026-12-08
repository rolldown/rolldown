/// The message of the error that caused `err`, for a log. A JS error gives only its message,
/// without the N-API status.
pub fn root_error_message(err: &anyhow::Error) -> String {
  let root = err.root_cause();
  #[cfg(feature = "napi")]
  if let Some(err) = root.downcast_ref::<napi::Error>() {
    return err.reason.clone();
  }
  root.to_string()
}
