/// Per-check severity setting.
///
/// - `Off` — suppress the check (`false`).
/// - `Warn` — emit a warning (`true` or `'warn'`).
/// - `Error` — promote the check to a hard build error (`'error'`).
///
/// Absent (`None` on `ChecksOptions`) uses the check's built-in default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSetting {
  Off,
  Warn,
  Error,
}

impl From<bool> for CheckSetting {
  #[inline]
  fn from(value: bool) -> Self {
    if value { Self::Warn } else { Self::Off }
  }
}

#[cfg(feature = "deserialize_bundler_options")]
impl<'de> serde::Deserialize<'de> for CheckSetting {
  fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Raw {
      Bool(bool),
      Str(String),
    }
    match Raw::deserialize(deserializer)? {
      Raw::Bool(false) => Ok(Self::Off),
      Raw::Bool(true) => Ok(Self::Warn),
      Raw::Str(s) => match s.as_str() {
        "warn" => Ok(Self::Warn),
        "error" => Ok(Self::Error),
        other => Err(serde::de::Error::custom(format!(
          "invalid check setting: expected boolean, 'warn', or 'error', got {other:?}"
        ))),
      },
    }
  }
}

#[cfg(feature = "deserialize_bundler_options")]
impl schemars::JsonSchema for CheckSetting {
  fn schema_name() -> std::borrow::Cow<'static, str> {
    "CheckSetting".into()
  }

  fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
      "description": "Per-check configuration. `false` disables the check, `true` or `'warn'` emits a warning, and `'error'` fails the build.",
      "enum": [false, true, "warn", "error"]
    })
  }
}
