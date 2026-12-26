use napi::Either;
use rolldown_common::CheckSetting;

/// Convert a JS-side `boolean | 'warn' | 'error'` value into a [`CheckSetting`].
pub fn either_to_check_setting(
  field: &str,
  value: Either<bool, String>,
) -> napi::Result<CheckSetting> {
  match value {
    Either::A(false) => Ok(CheckSetting::Off),
    Either::A(true) => Ok(CheckSetting::Warn),
    Either::B(s) => match s.as_str() {
      "warn" => Ok(CheckSetting::Warn),
      "error" => Ok(CheckSetting::Error),
      other => Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!(
          "Invalid value for `checks.{field}`: expected `boolean`, `'warn'`, or `'error'`, got `{other}`"
        ),
      )),
    },
  }
}
