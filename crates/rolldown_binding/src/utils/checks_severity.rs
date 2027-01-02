use napi::Either;
use rolldown_common::CheckSetting;

/// Convert a JS-side `boolean | 'warn' | 'error'` value into a [`CheckSetting`].
pub fn check_setting(
  field: &str,
  value: Option<Either<bool, String>>,
) -> napi::Result<Option<CheckSetting>> {
  match value {
    None => Ok(None),
    Some(Either::A(enabled)) => Ok(Some(enabled.into())),
    Some(Either::B(value)) => value.parse().map(Some).map_err(|err| {
      napi::Error::new(
        napi::Status::InvalidArg,
        format!("Invalid value for `checks.{field}`: {err}, got `{value}`"),
      )
    }),
  }
}
