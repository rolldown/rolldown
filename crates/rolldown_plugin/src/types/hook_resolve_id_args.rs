use std::sync::Arc;

use rolldown_common::{ImportAttributes, ImportKind};

use super::custom_field::CustomField;

#[derive(Debug)]
pub struct HookResolveIdArgs<'a> {
  pub importer: Option<&'a str>,
  pub specifier: &'a str,
  pub is_entry: bool,
  // Rollup doesn't have a `kind` field, but rolldown supports cjs, css by default. So we need this
  // field to determine the import kind.
  pub kind: ImportKind,
  pub custom: Arc<CustomField>,
  /// The attributes of the import being resolved. Always empty without
  /// `experimental.importAttributes`.
  pub attributes: &'a ImportAttributes,
  /// `importer` without its source phase marker and import attributes.
  pub importer_raw_id: Option<&'a str>,
  /// The import attributes of the importer itself. Always empty without
  /// `experimental.importAttributes`.
  pub importer_attributes: &'a ImportAttributes,
  /// `true` when the importer is a source phase module. The phase of the import being resolved is
  /// not here: resolution does not depend on it. See internal-docs/source-phase-imports/design.md.
  pub importer_source_phase: bool,
}
