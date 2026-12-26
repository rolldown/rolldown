/// Per-check severity setting.
///
/// - `Off` — suppress the check (`false`).
/// - `Warn` — report at the usual log level (`true` or `'warn'`).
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

impl std::str::FromStr for CheckSetting {
  type Err = &'static str;

  fn from_str(value: &str) -> Result<Self, Self::Err> {
    match value {
      "warn" => Ok(Self::Warn),
      "error" => Ok(Self::Error),
      _ => Err("expected a boolean, 'warn', or 'error'"),
    }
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
      Raw::Bool(enabled) => Ok(enabled.into()),
      Raw::Str(value) => value.parse().map_err(serde::de::Error::custom),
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
