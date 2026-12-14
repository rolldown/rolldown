use std::{
  borrow::{Borrow, Cow},
  cmp::Ordering,
  hash::{Hash, Hasher},
  path::{Path, PathBuf},
};

use arcstr::ArcStr;
use rolldown_std_utils::PathExt as _;
use sugar_path::SugarPath as _;

use super::{import_attributes::ImportAttributes, stable_module_id::StableModuleId};

const EMPTY_MODULE_PREFIX: &str = "\0rolldown/empty.js?";
const SOURCE_PHASE_MARKER: &str = "phase=source";

/// Splits the source phase marker off the end of `id`, which has no import attributes:
/// `/a.wasm?phase=source` gives `/a.wasm`. Only the form that
/// [`ModuleId::new_source_phase`] builds counts, so `/a&phase=source` stays a file name.
fn strip_source_phase_marker(id: &str) -> Option<&str> {
  let rest = id.strip_suffix(SOURCE_PHASE_MARKER)?;
  match rest.strip_suffix('&') {
    Some(raw_id) => raw_id.contains('?').then_some(raw_id),
    None => rest.strip_suffix('?').filter(|raw_id| !raw_id.contains('?')),
  }
}

/// The parts of a module id string. See [`split_module_id`].
#[derive(Debug, PartialEq, Eq)]
pub struct ModuleIdParts<'a> {
  /// The file: the id without the source phase marker and the import attributes.
  pub raw_id: &'a str,
  pub attributes: ImportAttributes,
  /// Whether the id is the source module of a source phase import.
  pub source_phase: bool,
}

impl<'a> ModuleIdParts<'a> {
  /// Splits only the source phase marker off `id`. Without `experimental.importAttributes`,
  /// attributes in an id are part of the raw id.
  pub fn ignoring_attributes(id: &'a str) -> Self {
    Self::split_source_phase(id, ImportAttributes::default())
  }

  fn split_source_phase(without_attributes: &'a str, attributes: ImportAttributes) -> Self {
    match strip_source_phase_marker(without_attributes) {
      Some(raw_id) => Self { raw_id, attributes, source_phase: true },
      None => Self { raw_id: without_attributes, attributes, source_phase: false },
    }
  }
}

/// Splits a module id string that Rolldown gave to JS, for example an `importer` that a plugin
/// passes back to `this.resolve`, into the parts that [`ModuleId::new_source_phase`] and
/// [`ModuleId::with_attributes`] build it from. A plugin has no other way to give the phase, as
/// for import attributes.
pub fn split_module_id(id: &str) -> ModuleIdParts<'_> {
  let (without_attributes, attributes) =
    ImportAttributes::parse_module_id(id).unwrap_or((id, ImportAttributes::default()));
  ModuleIdParts::split_source_phase(without_attributes, attributes)
}

/// Classification of a [`ModuleId`]'s string identity.
///
/// A module id coming out of resolution is *sometimes* a real filesystem path
/// and sometimes not (virtual modules, bare specifiers, URLs, …). The kind is
/// computed once at construction so path operations only run where they make
/// sense, instead of treating every id as a path and round-tripping the bytes
/// through `Path`/`to_string_lossy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleIdKind {
  /// An absolute filesystem path; path operations are meaningful.
  Path,
  /// A virtual module id, prefixed with `\0` (Rollup convention).
  Virtual,
  /// Anything else: bare specifier (`react`), URL (`https://…`), data URI,
  /// relative specifier, etc. Not a filesystem path.
  Bare,
}

/// `ModuleId` is the unique string identifier for each module.
/// - It will be used to identify the module in the whole bundle.
/// - Users could stored the `ModuleId` to track the module in different stages/hooks.
///
/// The backing string is an [`ArcStr`] — cheap to clone and the durable identity
/// that survives across (incremental) builds. The hot key for the module graph is
/// the ephemeral per-build integer handle [`ModuleIdx`](crate::ModuleIdx), not this
/// type, so `ModuleId` optimizes for being a faithful, lossless string/path identity.
#[derive(Clone)]
pub struct ModuleId {
  inner: ArcStr,
  kind: ModuleIdKind,
  /// Length of the raw id when `inner` has a suffix after it (the source phase marker, the import
  /// attributes or both), [`NO_SUFFIX`] otherwise.
  raw_len: u32,
  /// Whether `inner` has the source phase marker after the raw id.
  source_phase: bool,
}

const NO_SUFFIX: u32 = u32::MAX;

/// `?phase=source` or `&phase=source`.
const SOURCE_PHASE_SUFFIX_LEN: usize = 1 + SOURCE_PHASE_MARKER.len();

fn to_raw_len(len: usize) -> u32 {
  u32::try_from(len).expect("module id should be shorter than 4 GiB")
}

impl ModuleId {
  /// The whole string is the raw id: `new` reads neither import attributes nor the source phase
  /// marker from it. Only [`with_attributes`](Self::with_attributes) and
  /// [`new_source_phase`](Self::new_source_phase) build an id with a suffix.
  #[inline]
  pub fn new(value: impl Into<ArcStr>) -> Self {
    let inner = value.into();
    Self { kind: Self::classify(&inner), inner, raw_len: NO_SUFFIX, source_phase: false }
  }

  /// The id of the module `id` resolves to when imported with `attributes`. The attributes
  /// become part of the id, so the same file imported with different attributes is a different
  /// module, while path operations keep working on the raw id.
  pub fn with_attributes(id: &str, attributes: &ImportAttributes) -> Self {
    if attributes.is_empty() {
      return Self::new(id);
    }
    let mut module_id = Self::new(attributes.compose_module_id(id));
    module_id.raw_len = to_raw_len(id.len());
    module_id
  }

  /// The inverse of [`raw_id`](Self::raw_id) and [`raw_id_suffix`](Self::raw_id_suffix) for an id
  /// without the source phase marker.
  pub fn from_raw_parts(raw_id: &str, attributes_suffix: &str) -> Self {
    if attributes_suffix.is_empty() {
      return Self::new(raw_id);
    }
    let mut id = Self::new(format!("{raw_id}{attributes_suffix}"));
    id.raw_len = to_raw_len(raw_id.len());
    id
  }

  /// Construct a `ModuleId` that is known at compile time to be a virtual id
  /// (e.g. the runtime module sentinel). The caller asserts the value is a
  /// virtual id; it is not re-classified, so this can be used in `const` context.
  #[inline]
  pub const fn new_virtual(inner: ArcStr) -> Self {
    Self { inner, kind: ModuleIdKind::Virtual, raw_len: NO_SUFFIX, source_phase: false }
  }

  /// Construct the sentinel id used for `browser: false` ignored modules,
  /// concatenated with the original resolved path so each ignored module
  /// stays distinguishable while sharing the empty-module load behavior.
  pub fn new_empty(original: &str) -> Self {
    Self::new(format!("{EMPTY_MODULE_PREFIX}{original}"))
  }

  fn classify(inner: &str) -> ModuleIdKind {
    if inner.starts_with('\0') {
      ModuleIdKind::Virtual
    } else if Path::new(inner).is_absolute() {
      ModuleIdKind::Path
    } else {
      ModuleIdKind::Bare
    }
  }

  pub fn kind(&self) -> ModuleIdKind {
    self.kind
  }

  /// Whether the id is an absolute filesystem path.
  pub fn is_path(&self) -> bool {
    matches!(self.kind, ModuleIdKind::Path)
  }

  /// The id without the source phase marker and the import attributes: the file that the module
  /// is read from and watched by.
  pub fn raw_id(&self) -> &str {
    if self.raw_len == NO_SUFFIX { &self.inner } else { &self.inner[..self.raw_len as usize] }
  }

  /// The id without its import attributes. It ends with the source phase marker for a source
  /// module, so it keeps a source module apart from the module of the same file.
  pub fn without_attributes(&self) -> &str {
    if self.source_phase {
      &self.inner[..self.raw_len as usize + SOURCE_PHASE_SUFFIX_LEN]
    } else {
      self.raw_id()
    }
  }

  /// The id without the source phase marker. Import attributes stay on the id so diagnostics can
  /// still tell attribute variants of the same file apart.
  pub fn without_source_phase(&self) -> Cow<'_, str> {
    if !self.source_phase {
      return Cow::Borrowed(self.as_str());
    }
    let raw_id = self.raw_id();
    let without_attrs_len = self.raw_len as usize + SOURCE_PHASE_SUFFIX_LEN;
    if without_attrs_len == self.inner.len() {
      Cow::Borrowed(raw_id)
    } else {
      // `inner` is `<raw_id>(?|&)phase=source&attributes=...`; keep the separator before
      // `phase=source` so the attributes stay a valid query (`?attributes=...` or `&attributes=...`).
      let separator = &self.inner[self.raw_len as usize..=self.raw_len as usize];
      let attributes = &self.inner[without_attrs_len + 1..];
      Cow::Owned(rolldown_utils::concat_string!(raw_id, separator, attributes))
    }
  }

  /// The part after [`raw_id`](Self::raw_id): the source phase marker and the import attributes,
  /// or `""`.
  pub fn raw_id_suffix(&self) -> &str {
    if self.raw_len == NO_SUFFIX { "" } else { &self.inner[self.raw_len as usize..] }
  }

  pub fn is_empty_module(&self) -> bool {
    self.as_str().starts_with(EMPTY_MODULE_PREFIX)
  }

  /// For an id created via `new_empty`, returns the original id portion.
  pub fn strip_empty_prefix(&self) -> Option<&str> {
    self.raw_id().strip_prefix(EMPTY_MODULE_PREFIX)
  }

  /// Construct the id of the module that holds the source of `original` for a source phase
  /// import (`import source x from 'mod'`). It is a separate module from `original`, so the same
  /// file can also be imported in the evaluation phase. The marker is a query, so the id keeps
  /// the kind of `original` and its stable id stays relative.
  ///
  /// The import attributes come after the marker: `<raw id>?phase=source&attributes=...`.
  /// [`raw_id`](Self::raw_id) strips both, as it strips the attributes of any other module, and
  /// [`is_source_phase`](Self::is_source_phase) tells the two modules of one file apart.
  ///
  /// Only this constructor sets the phase. A `?phase=source` that a resolved id already has,
  /// for example from a specifier, is a normal query.
  /// See internal-docs/source-phase-imports/design.md.
  pub fn new_source_phase(original: &Self, attributes: &ImportAttributes) -> Self {
    let raw_id = original.raw_id();
    let separator = if raw_id.contains('?') { '&' } else { '?' };
    let without_attributes = format!("{raw_id}{separator}{SOURCE_PHASE_MARKER}");
    let mut module_id = if attributes.is_empty() {
      Self::new(without_attributes)
    } else {
      Self::new(attributes.compose_module_id(&without_attributes))
    };
    module_id.raw_len = to_raw_len(raw_id.len());
    module_id.source_phase = true;
    module_id
  }

  /// Whether this is the source module of a source phase import, made by
  /// [`new_source_phase`](Self::new_source_phase). The flag decides, not the string.
  pub fn is_source_phase(&self) -> bool {
    self.source_phase
  }

  pub fn as_str(&self) -> &str {
    self.as_arc_str().as_str()
  }

  pub fn as_arc_str(&self) -> &ArcStr {
    &self.inner
  }

  /// Borrow the id as a filesystem [`Path`], but only when it actually is one
  /// (an absolute path). Returns `None` for virtual ids, bare specifiers, URLs,
  /// etc. This is a zero-cost view (`Path::new`); use it to *gate* path logic so
  /// non-path ids don't get silently path-parsed. Import attributes are not part of the path.
  pub fn as_path(&self) -> Option<&Path> {
    self.is_path().then(|| Path::new(self.raw_id()))
  }

  /// Whether the id is a filesystem path inside a `node_modules` directory.
  /// Non-path ids (virtual, bare, URL) are never in `node_modules`.
  pub fn is_in_node_modules(&self) -> bool {
    self.as_path().is_some_and(rolldown_std_utils::PathExt::is_in_node_modules)
  }

  /// A short, human-meaningful name derived from the id, used for chunk and
  /// variable naming. This intentionally applies the file-name heuristic to the
  /// raw id regardless of kind (e.g. a virtual `\0…/empty.js?x` still yields
  /// `empty`), matching historical behavior — naming is a heuristic, not a path
  /// operation, so it is not gated on [`is_path`](Self::is_path).
  pub fn representative_name(&self) -> Cow<'_, str> {
    Path::new(self.raw_id()).representative_file_name()
  }

  /// The raw id relative to `root`, without import attributes.
  pub fn relative_path(&self, root: impl AsRef<Path>) -> PathBuf {
    Path::new(self.raw_id()).relative(root).into_owned()
  }

  pub fn stabilize(&self, cwd: &Path) -> StableModuleId {
    StableModuleId::new(self, cwd)
  }

  pub fn into_inner(self) -> ArcStr {
    self.inner
  }
}

impl Default for ModuleId {
  fn default() -> Self {
    Self {
      inner: ArcStr::default(),
      kind: ModuleIdKind::Bare,
      raw_len: NO_SUFFIX,
      source_phase: false,
    }
  }
}

impl std::fmt::Debug for ModuleId {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    std::fmt::Debug::fmt(self.as_str(), f)
  }
}

impl std::fmt::Display for ModuleId {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    std::fmt::Display::fmt(self.as_str(), f)
  }
}

// `Eq`/`Ord`/`Hash`/`Borrow<str>` are implemented in terms of `as_str()` (byte-exact,
// ignoring the kind discriminant). This keeps the `&str`-lookup contract below: a
// `ModuleId` hashes and compares identically to its string, so the same string always
// classifies to one variant and the maps keyed by `ModuleId` stay consistent.
impl PartialEq for ModuleId {
  fn eq(&self, other: &Self) -> bool {
    self.as_str() == other.as_str()
  }
}

impl Eq for ModuleId {}

impl PartialOrd for ModuleId {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for ModuleId {
  fn cmp(&self, other: &Self) -> Ordering {
    self.as_str().cmp(other.as_str())
  }
}

impl Hash for ModuleId {
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.as_str().hash(state);
  }
}

impl AsRef<str> for ModuleId {
  fn as_ref(&self) -> &str {
    self.as_str()
  }
}

impl std::ops::Deref for ModuleId {
  type Target = str;

  fn deref(&self) -> &Self::Target {
    self.as_str()
  }
}

impl From<&str> for ModuleId {
  fn from(value: &str) -> Self {
    Self::new(value)
  }
}

impl From<String> for ModuleId {
  fn from(value: String) -> Self {
    Self::new(value)
  }
}

impl From<ArcStr> for ModuleId {
  fn from(value: ArcStr) -> Self {
    Self::new(value)
  }
}

// This allows to use `&str` to lookup `HashMap<ModuleId, V>`. For `&String`, since it could coerce to `&str`, it also works.
impl Borrow<str> for ModuleId {
  fn borrow(&self) -> &str {
    self.as_str()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn source_phase_id_strips_the_marker_from_the_raw_id() {
    let attributes = ImportAttributes::from_entries([("type", "x")]);
    for (original, without_attributes) in [
      (ModuleId::new("/src/a.wasm"), "/src/a.wasm?phase=source"),
      (ModuleId::new("/src/a.wasm?v=1"), "/src/a.wasm?v=1&phase=source"),
      (ModuleId::with_attributes("/src/a.wasm", &attributes), "/src/a.wasm?phase=source"),
    ] {
      let id = ModuleId::new_source_phase(&original, &attributes);
      assert!(id.is_source_phase());
      assert_eq!(id.raw_id(), original.raw_id());
      assert_eq!(id.without_attributes(), without_attributes);
      assert_eq!(id.without_source_phase(), attributes.compose_module_id(original.raw_id()));
      assert_eq!(id.as_str(), attributes.compose_module_id(without_attributes));
      // JS gives the id back as a string. Splitting it must give the same parts.
      assert_eq!(
        split_module_id(id.as_str()),
        ModuleIdParts {
          raw_id: original.raw_id(),
          attributes: attributes.clone(),
          source_phase: true
        }
      );
      // A source module of a source module is the same module.
      assert_eq!(ModuleId::new_source_phase(&id, &attributes), id);
    }

    let id =
      ModuleId::new_source_phase(&ModuleId::new("/src/a.wasm"), &ImportAttributes::default());
    assert_eq!(id.as_str(), "/src/a.wasm?phase=source");
    assert_eq!(id.raw_id_suffix(), "?phase=source");
    assert_eq!(id.without_source_phase(), "/src/a.wasm");

    // Only `new_source_phase` sets the phase. The same string from anywhere else, for example a
    // written specifier, is a normal id.
    let written = ModuleId::new("/src/a.wasm?phase=source");
    assert!(!written.is_source_phase());
    assert_eq!(written.raw_id(), "/src/a.wasm?phase=source");
    assert_eq!(written.without_source_phase(), "/src/a.wasm?phase=source");
    assert_eq!(written, id);
    let written = ModuleId::with_attributes("/src/a.wasm?phase=source", &attributes);
    assert!(!written.is_source_phase());
    assert_eq!(written.raw_id(), "/src/a.wasm?phase=source");
    assert_eq!(written.without_source_phase(), written.as_str());
    // The source module of such an id is the source module of the file `a.wasm?phase=source`.
    let id = ModuleId::new_source_phase(&written, &ImportAttributes::default());
    assert_eq!(id.as_str(), "/src/a.wasm?phase=source&phase=source");
    assert_eq!(id.raw_id(), "/src/a.wasm?phase=source");
    assert_eq!(id.without_source_phase(), "/src/a.wasm?phase=source");
    let id_with_attrs = ModuleId::new_source_phase(&written, &attributes);
    assert_eq!(id_with_attrs.without_source_phase(), written.as_str());

    // `split_module_id` reads only the form that `new_source_phase` builds.
    for opaque in [
      "/src/a&phase=source",
      "/src/a.wasm?v=1?phase=source",
      // A query that only ends with the marker text.
      "/src/a.wasm?xphase=source",
      "/src/a.wasm?v=1&xphase=source",
    ] {
      assert!(!split_module_id(opaque).source_phase);
    }
    assert_eq!(
      ModuleIdParts::ignoring_attributes("/src/a.wasm?phase=source&attributes=%7B%7D"),
      ModuleIdParts {
        raw_id: "/src/a.wasm?phase=source&attributes=%7B%7D",
        attributes: ImportAttributes::default(),
        source_phase: false
      }
    );

    let plain = ModuleId::new("/src/a.wasm");
    assert!(!plain.is_source_phase());
    assert_eq!(plain.without_attributes(), "/src/a.wasm");
    assert_eq!(plain.without_source_phase(), "/src/a.wasm");
    assert_eq!(plain.raw_id_suffix(), "");
    assert_eq!(
      split_module_id("/src/a.wasm"),
      ModuleIdParts {
        raw_id: "/src/a.wasm",
        attributes: ImportAttributes::default(),
        source_phase: false
      }
    );
  }
}
