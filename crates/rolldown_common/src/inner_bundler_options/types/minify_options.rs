use crate::{NormalizedBundlerOptions, OutputFormat};
use oxc::{
  codegen::LegalComment,
  mangler::{MangleOptions, MangleOptionsKeepNames},
  minifier::{CompressOptions, CompressOptionsKeepNames, CompressOptionsUnused, TreeShakeOptions},
  transformer::EngineTargets,
};
use oxc_str::CompactStr;
use rustc_hash::FxHashSet;
#[cfg(feature = "deserialize_bundler_options")]
use schemars::JsonSchema;
#[cfg(feature = "deserialize_bundler_options")]
use serde::Deserialize;

#[derive(Default, Debug, Clone)]
pub struct RawMangleOptions {
  pub top_level: Option<bool>,
  pub keep_names: Option<MangleOptionsKeepNames>,
  pub reserved: Option<FxHashSet<CompactStr>>,
  pub debug: Option<bool>,
}

impl RawMangleOptions {
  #[must_use]
  pub fn into_mangle_options(self, keep_names: bool, output_format: OutputFormat) -> MangleOptions {
    MangleOptions {
      // IIFE need to preserve top level names
      top_level: Some(self.top_level.unwrap_or(!matches!(output_format, OutputFormat::Iife))),
      keep_names: self.keep_names.unwrap_or(if keep_names {
        MangleOptionsKeepNames::all_true()
      } else {
        MangleOptionsKeepNames::all_false()
      }),
      reserved: self.reserved.unwrap_or_default(),
      debug: self.debug.unwrap_or(false),
    }
  }
}

#[derive(Default, Debug, Clone)]
pub struct RawCompressOptions {
  pub target: Option<EngineTargets>,
  pub drop_debugger: Option<bool>,
  pub drop_console: Option<bool>,
  pub join_vars: Option<bool>,
  pub sequences: Option<bool>,
  pub unused: Option<CompressOptionsUnused>,
  pub keep_names: Option<CompressOptionsKeepNames>,
  pub treeshake: Option<TreeShakeOptions>,
  pub drop_labels: Option<FxHashSet<String>>,
  pub max_iterations: Option<u8>,
}

impl RawCompressOptions {
  #[must_use]
  pub fn into_compress_options(
    self,
    target: EngineTargets,
    keep_names: bool,
    treeshake: TreeShakeOptions,
  ) -> CompressOptions {
    let smallest = CompressOptions::smallest();
    CompressOptions {
      target: self.target.unwrap_or(target),
      drop_debugger: self.drop_debugger.unwrap_or(smallest.drop_debugger),
      drop_console: self.drop_console.unwrap_or(smallest.drop_console),
      join_vars: self.join_vars.unwrap_or(smallest.join_vars),
      sequences: self.sequences.unwrap_or(smallest.sequences),
      unused: self.unused.unwrap_or(smallest.unused),
      keep_names: self.keep_names.unwrap_or(if keep_names {
        CompressOptionsKeepNames::all_true()
      } else {
        CompressOptionsKeepNames::all_false()
      }),
      treeshake: self.treeshake.unwrap_or(treeshake),
      drop_labels: self.drop_labels.unwrap_or(smallest.drop_labels),
      max_iterations: self.max_iterations.or(smallest.max_iterations),
    }
  }
}

#[derive(Debug, Clone, Default)]
pub enum RawMinifyOptions {
  Bool(bool),
  #[default]
  DeadCodeEliminationOnly,
  Object(Box<RawMinifyOptionsDetailed>),
}

/// Original source and flags from a JavaScript `RegExp`.
#[derive(Debug, Clone)]
pub struct ManglePropertiesPattern {
  pub source: String,
  pub flags: String,
}

#[derive(Debug, Clone)]
pub struct ManglePropertiesPatterns {
  pub include: ManglePropertiesPattern,
  pub exclude: Option<ManglePropertiesPattern>,
}

#[derive(Debug, Clone)]
pub struct RawManglePropertiesOptions {
  pub options: oxc::minifier::ManglePropertiesOptions,
  pub patterns: ManglePropertiesPatterns,
}

#[derive(Debug, Clone)]
pub struct RawMinifyOptionsDetailed {
  pub mangle: Option<RawMangleOptions>,
  pub mangle_properties: Option<Box<RawManglePropertiesOptions>>,
  pub compress: Option<RawCompressOptions>,
  pub remove_whitespace: bool,
  pub ascii_only: bool,
  pub legal_comments: Option<LegalComment>,
}

impl RawMinifyOptions {
  /// Returns `true` only for full minification modes (`Bool(true)` or `Object`).
  /// `DeadCodeEliminationOnly` is not considered production since it only performs DCE.
  #[must_use]
  #[inline]
  pub fn is_production(&self) -> bool {
    matches!(self, Self::Bool(true) | Self::Object(_))
  }
}

impl RawMinifyOptions {
  pub fn normalize(self, options: &NormalizedBundlerOptions) -> MinifyOptions {
    match self {
      RawMinifyOptions::Bool(value) => {
        if value {
          let keep_names = options.keep_names;
          let mangle = RawMangleOptions::default().into_mangle_options(keep_names, options.format);
          let compress = RawCompressOptions::default().into_compress_options(
            options.transform_options.target.clone(),
            keep_names,
            TreeShakeOptions::from(&options.treeshake),
          );
          MinifyOptions::Enabled(EnabledMinifyOptions {
            options: oxc::minifier::MinifierOptions {
              mangle: Some(mangle),
              mangle_properties: None,
              compress: Some(compress),
            },
            remove_whitespace: true,
            ascii_only: false,
            legal_comments: None,
            mangle_properties_patterns: None,
          })
        } else {
          MinifyOptions::Disabled
        }
      }
      RawMinifyOptions::DeadCodeEliminationOnly => {
        MinifyOptions::DeadCodeEliminationOnly(oxc::minifier::MinifierOptions {
          mangle: None,
          mangle_properties: None,
          compress: Some(CompressOptions {
            // For `dce-only`, disable all syntax transforming optimizations
            target: EngineTargets::from_target("es2015").expect("es2015 to be a valid target"),
            treeshake: TreeShakeOptions::from(&options.treeshake),
            ..CompressOptions::dce()
          }),
        })
      }
      RawMinifyOptions::Object(value) => {
        let RawMinifyOptionsDetailed {
          mangle,
          mangle_properties,
          compress,
          remove_whitespace,
          ascii_only,
          legal_comments,
        } = *value;
        let mangle = mangle.map(|m| m.into_mangle_options(options.keep_names, options.format));
        let compress = compress.map(|c| {
          c.into_compress_options(
            options.transform_options.target.clone(),
            options.keep_names,
            TreeShakeOptions::from(&options.treeshake),
          )
        });
        let (mangle_properties, mangle_properties_patterns) = mangle_properties.map_or_else(
          || (None, None),
          |mangle_properties| (Some(mangle_properties.options), Some(mangle_properties.patterns)),
        );
        MinifyOptions::Enabled(EnabledMinifyOptions {
          options: oxc::minifier::MinifierOptions { mangle, mangle_properties, compress },
          remove_whitespace,
          ascii_only,
          legal_comments,
          mangle_properties_patterns,
        })
      }
    }
    //
  }
}

impl From<bool> for RawMinifyOptions {
  fn from(value: bool) -> Self {
    RawMinifyOptions::Bool(value)
  }
}

#[derive(Debug, Clone)]
pub enum MinifyOptions {
  Disabled,
  DeadCodeEliminationOnly(oxc::minifier::MinifierOptions),
  /// Setting all values to false in `MinifyOptionsObject` means DCE only.
  Enabled(EnabledMinifyOptions),
}

#[derive(Debug, Clone)]
pub struct EnabledMinifyOptions {
  pub options: oxc::minifier::MinifierOptions,
  pub remove_whitespace: bool,
  pub ascii_only: bool,
  pub legal_comments: Option<LegalComment>,
  pub mangle_properties_patterns: Option<ManglePropertiesPatterns>,
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn object_all_true_equals_bool_true() {
    let options = NormalizedBundlerOptions::default();

    let from_bool = RawMinifyOptions::Bool(true).normalize(&options);
    let from_object = RawMinifyOptions::Object(Box::new(RawMinifyOptionsDetailed {
      mangle: Some(RawMangleOptions::default()),
      mangle_properties: None,
      compress: Some(RawCompressOptions::default()),
      remove_whitespace: true,
      ascii_only: false,
      legal_comments: None,
    }))
    .normalize(&options);

    assert_eq!(format!("{from_bool:?}"), format!("{from_object:?}"));
  }
}

/// A simple minify option that can be either a boolean or a string, used for rolldown rust testing.
#[cfg(feature = "deserialize_bundler_options")]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(rename_all = "camelCase", deny_unknown_fields, untagged)
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleMinifyOptions {
  Boolean(bool),
  String(String),
}
