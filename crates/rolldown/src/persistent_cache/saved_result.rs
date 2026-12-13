use std::{borrow::Cow, path::Path, sync::Arc};

use arcstr::ArcStr;
use rolldown_common::{
  EmittedAsset, EmittedChunk, EmittedPrebuiltChunk, ImportAttributes, ImportKind, JsModuleMeta,
  JsModuleMetaEntry, Log, LogLevel, LogLocation, ModuleDefFormat, ModuleId, ModuleType,
  PackageJson, PluginIdx, PreserveEntrySignatures, ResolvedExternal, ResolvedId,
  SourcemapChainElement, StrOrBytes,
  bundler_options::{CachePathRelocator, PortablePath},
  side_effects::HookSideEffects,
};
use rolldown_plugin::{__inner::infer_module_def_format, RecordedAction};
use rolldown_sourcemap::SourceMap;
use rolldown_utils::url::clean_url;

use super::codec::{Decoder, Encoder};

/// What the persistent cache saves for a module: the state after `transform`, the resolve result
/// of each import, and the actions of the skipped hooks that Rolldown does again on reuse.
#[derive(Debug)]
pub struct SavedResult {
  pub source: StrOrBytes,
  pub module_type: ModuleType,
  /// Only the value that `load` or `transform` returned. The value from the importer's
  /// `resolveId` is part of the importer's resolve results.
  pub hook_side_effects: Option<HookSideEffects>,
  /// Only the `meta` that the JS `load` and `transform` hooks returned, like `hook_side_effects`.
  pub js_meta: JsModuleMeta,
  pub sourcemap_chain: Vec<SourcemapChainElement>,
  pub declared_module_size: Option<usize>,
  pub is_read_from_disk: bool,
  pub resolved: Vec<SavedResolve>,
  /// The actions of the `load` and `transform` hooks. Done again before the module is parsed.
  pub actions: Vec<RecordedAction>,
  /// The actions of the resolve hooks for the imports of the module. Done again after the
  /// imports are resolved, because a `transform_ast` hook runs between the two groups.
  pub resolve_actions: Vec<RecordedAction>,
}

/// Imports with the same specifier, kind and attributes share one resolve result, as in
/// `resolve_dependencies`.
#[derive(Debug)]
pub struct SavedResolve {
  pub specifier: String,
  pub kind: ImportKind,
  pub attributes: ImportAttributes,
  /// `None` stands for `ResolveError::NotFound`.
  pub resolved: Option<SavedResolvedId>,
}

/// The fields of a `ResolvedId` that cannot be filled in again. `module_def_format` and the
/// `package.json` itself are filled in again on reuse.
#[derive(Debug)]
pub struct SavedResolvedId {
  pub module_def_format: DefFormatFrom,
  pub id: ModuleId,
  pub attributes: ImportAttributes,
  pub external: ResolvedExternal,
  pub normalize_external_id: Option<bool>,
  pub package_json_path: Option<String>,
  pub side_effects: Option<HookSideEffects>,
  pub is_external_without_side_effects: bool,
  pub js_meta: Option<Arc<JsModuleMeta>>,
  /// `id` was the path of a file when the import was resolved. A reuse checks that the file is
  /// still there: without it, the import resolves to another module or to none. An id that was
  /// not a file, such as one that a `load` hook makes, is not checked.
  pub is_file: bool,
}

/// How to fill in `module_def_format` again, so that a change to the `type` field of
/// `package.json` takes effect. A `resolveId` hook gives a format inferred from the whole id. The
/// built-in resolver infers it from the path without `?query` and `#fragment`.
#[derive(Debug, Clone, Copy)]
pub enum DefFormatFrom {
  Id,
  IdWithoutQuery,
  /// Neither inference gives the value, for example the runtime module. It is kept as it was.
  Fixed(ModuleDefFormat),
}

impl DefFormatFrom {
  fn of(resolved_id: &ResolvedId) -> Self {
    let raw_id = resolved_id.id.raw_id();
    let package_json = resolved_id.package_json.as_ref();
    if infer_module_def_format(raw_id, package_json) == resolved_id.module_def_format {
      Self::Id
    } else if infer_module_def_format(clean_url(raw_id), package_json)
      == resolved_id.module_def_format
    {
      Self::IdWithoutQuery
    } else {
      Self::Fixed(resolved_id.module_def_format)
    }
  }

  pub fn infer(self, raw_id: &str, package_json: Option<&Arc<PackageJson>>) -> ModuleDefFormat {
    match self {
      Self::Id => infer_module_def_format(raw_id, package_json),
      Self::IdWithoutQuery => infer_module_def_format(clean_url(raw_id), package_json),
      Self::Fixed(format) => format,
    }
  }
}

impl SavedResolvedId {
  /// Call it right after the resolution, so that `is_file` says whether the file existed then.
  pub fn from_resolved_id(resolved_id: &ResolvedId, is_file: impl FnOnce(&Path) -> bool) -> Self {
    let mut saved = Self {
      module_def_format: DefFormatFrom::of(resolved_id),
      id: resolved_id.id.clone(),
      attributes: resolved_id.attributes.clone(),
      external: resolved_id.external,
      normalize_external_id: resolved_id.normalize_external_id,
      package_json_path: resolved_id
        .package_json
        .as_ref()
        .map(|package_json| package_json.realpath().to_string_lossy().into_owned()),
      side_effects: resolved_id.side_effects,
      is_external_without_side_effects: resolved_id.is_external_without_side_effects,
      js_meta: resolved_id.js_meta.clone(),
      is_file: false,
    };
    saved.is_file = saved.target_is_file(is_file);
    saved
  }

  /// Whether the module of this resolution is loaded from a file that exists now. An external
  /// module is not loaded, so it never counts.
  pub fn target_is_file(&self, is_file: impl FnOnce(&Path) -> bool) -> bool {
    !self.external.is_external() && self.id.as_path().is_some_and(is_file)
  }
}

/// Encoded [`SavedResult`] bytes together with whether the result referenced any absolute
/// filesystem path outside `cwd` (such as an ancestor `node_modules` package or shared workspace
/// file) and should therefore stay scoped to `cwd`.
pub struct EncodedSavedResult {
  pub bytes: Vec<u8>,
  pub references_outside_cwd: bool,
}

impl SavedResult {
  pub fn encode(&self, relocator: &CachePathRelocator) -> EncodedSavedResult {
    let mut e = Encoder::new();
    let mut references_outside_cwd = false;
    write_str_or_bytes(&mut e, &self.source);
    write_module_type(&mut e, &self.module_type);
    e.opt(self.hook_side_effects, write_hook_side_effects);
    write_js_meta(&mut e, &self.js_meta);
    e.seq(self.sourcemap_chain.iter(), |e, element| {
      write_sourcemap_element(e, element, relocator);
    });
    e.opt(self.declared_module_size, Encoder::usize);
    e.bool(self.is_read_from_disk);
    e.seq(self.resolved.iter(), |e, saved| {
      e.str(&saved.specifier);
      e.u8(import_kind_tag(saved.kind));
      write_attributes(e, &saved.attributes);
      e.opt(saved.resolved.as_ref(), |e, resolved| {
        write_saved_resolved_id(e, resolved, relocator, &mut references_outside_cwd);
      });
    });
    e.seq(self.actions.iter(), |e, action| {
      write_action(e, action, relocator, &mut references_outside_cwd);
    });
    e.seq(self.resolve_actions.iter(), |e, action| {
      write_action(e, action, relocator, &mut references_outside_cwd);
    });
    EncodedSavedResult { bytes: e.finish(), references_outside_cwd }
  }

  pub fn decode(bytes: &[u8], relocator: &CachePathRelocator) -> Option<Self> {
    let mut d = Decoder::new(bytes);
    let result = Self {
      source: read_str_or_bytes(&mut d)?,
      module_type: read_module_type(&mut d)?,
      hook_side_effects: d.opt(read_hook_side_effects)?,
      js_meta: read_js_meta(&mut d)?,
      sourcemap_chain: d.seq(|d| read_sourcemap_element(d, relocator))?,
      declared_module_size: d.opt(Decoder::usize)?,
      is_read_from_disk: d.bool()?,
      resolved: d.seq(|d| {
        Some(SavedResolve {
          specifier: d.string()?,
          kind: import_kind_from_tag(d.u8()?)?,
          attributes: read_attributes(d)?,
          resolved: d.opt(|d| read_saved_resolved_id(d, relocator))?,
        })
      })?,
      actions: d.seq(|d| read_action(d, relocator))?,
      resolve_actions: d.seq(|d| read_action(d, relocator))?,
    };
    d.is_empty().then_some(result)
  }
}

fn write_relocated_str(e: &mut Encoder, relocator: &CachePathRelocator, value: &str) {
  match relocator.split(value) {
    PortablePath::Raw(s) => {
      e.u8(0);
      e.str(s);
    }
    PortablePath::CwdNative(s) => {
      e.u8(1);
      e.str(s);
    }
    PortablePath::CwdSlash(s) => {
      e.u8(2);
      e.str(s);
    }
    PortablePath::LogicalNative(s) => {
      e.u8(3);
      e.str(s);
    }
    PortablePath::LogicalSlash(s) => {
      e.u8(4);
      e.str(s);
    }
  }
}

fn read_relocated_str(d: &mut Decoder, relocator: &CachePathRelocator) -> Option<String> {
  let portable = match d.u8()? {
    0 => PortablePath::Raw(d.str()?),
    1 => PortablePath::CwdNative(d.str()?),
    2 => PortablePath::CwdSlash(d.str()?),
    3 => PortablePath::LogicalNative(d.str()?),
    4 => PortablePath::LogicalSlash(d.str()?),
    _ => return None,
  };
  Some(relocator.join(portable).into_owned())
}

fn write_opt_relocated_str(e: &mut Encoder, relocator: &CachePathRelocator, value: Option<&str>) {
  e.opt(value, |e, s| write_relocated_str(e, relocator, s));
}

fn write_str_or_bytes(e: &mut Encoder, value: &StrOrBytes) {
  match value {
    StrOrBytes::Str(s) => {
      e.u8(0);
      e.str(s);
    }
    StrOrBytes::Bytes(b) => {
      e.u8(1);
      e.bytes(b);
    }
  }
}

fn read_str_or_bytes(d: &mut Decoder) -> Option<StrOrBytes> {
  match d.u8()? {
    0 => Some(StrOrBytes::Str(d.string()?)),
    1 => Some(StrOrBytes::Bytes(d.bytes()?.to_vec())),
    _ => None,
  }
}

fn write_module_type(e: &mut Encoder, value: &ModuleType) {
  // A custom type can have the name of a built-in one, so it gets its own tag.
  match value {
    ModuleType::Custom(name) => {
      e.u8(1);
      e.str(name);
    }
    known => {
      e.u8(0);
      e.str(&known.to_string());
    }
  }
}

fn read_module_type(d: &mut Decoder) -> Option<ModuleType> {
  match d.u8()? {
    0 => ModuleType::from_known_str(d.str()?).ok(),
    1 => Some(ModuleType::Custom(d.string()?)),
    _ => None,
  }
}

fn write_hook_side_effects(e: &mut Encoder, value: HookSideEffects) {
  e.u8(match value {
    HookSideEffects::True => 0,
    HookSideEffects::False => 1,
    HookSideEffects::NoTreeshake => 2,
  });
}

fn read_hook_side_effects(d: &mut Decoder) -> Option<HookSideEffects> {
  match d.u8()? {
    0 => Some(HookSideEffects::True),
    1 => Some(HookSideEffects::False),
    2 => Some(HookSideEffects::NoTreeshake),
    _ => None,
  }
}

fn write_js_meta(e: &mut Encoder, meta: &JsModuleMeta) {
  e.seq(meta.entries().iter(), |e, entry| {
    e.str(&entry.key);
    e.opt_str(entry.json.as_deref());
  });
}

fn read_js_meta(d: &mut Decoder) -> Option<JsModuleMeta> {
  let entries = d.seq(|d| Some(JsModuleMetaEntry { key: d.string()?, json: d.opt_string()? }))?;
  Some(JsModuleMeta::new(entries))
}

fn sourcemap_needs_relocation(map: &SourceMap, relocator: &CachePathRelocator) -> bool {
  if !relocator.is_enabled() {
    return false;
  }
  map.get_file().is_some_and(|s| !matches!(relocator.split(s), PortablePath::Raw(_)))
    || map.get_source_root().is_some_and(|s| !matches!(relocator.split(s), PortablePath::Raw(_)))
    || map.get_sources().flatten().any(|s| !matches!(relocator.split(s), PortablePath::Raw(_)))
}

fn write_sourcemap(e: &mut Encoder, map: &SourceMap, relocator: &CachePathRelocator) {
  if !sourcemap_needs_relocation(map, relocator) {
    e.u8(0);
    e.str(&map.to_json_string());
    return;
  }
  let mut parts = map.clone().into_parts();
  if let Some(file) = parts.file.as_deref() {
    parts.file = Some(Cow::Owned(relocator.to_portable_str(file).into_owned()));
  }
  if let Some(source_root) = parts.source_root.as_deref() {
    parts.source_root = Some(Cow::Owned(relocator.to_portable_str(source_root).into_owned()));
  }
  for source in &mut parts.sources {
    if let Some(src) = source.as_deref() {
      *source = Some(Cow::Owned(relocator.to_portable_str(src).into_owned()));
    }
  }
  e.u8(1);
  e.str(&SourceMap::from_parts(parts).to_json_string());
}

fn read_sourcemap(d: &mut Decoder, relocator: &CachePathRelocator) -> Option<SourceMap> {
  let relocated = match d.u8()? {
    0 => false,
    1 => true,
    _ => return None,
  };
  let map = rolldown_sourcemap::sourcemap_from_json(d.str()?)?;
  if !relocated {
    return Some(map);
  }
  let mut parts = map.into_parts();
  if let Some(file) = parts.file.as_deref() {
    parts.file = Some(Cow::Owned(relocator.from_portable_str(file).into_owned()));
  }
  if let Some(source_root) = parts.source_root.as_deref() {
    parts.source_root = Some(Cow::Owned(relocator.from_portable_str(source_root).into_owned()));
  }
  for source in &mut parts.sources {
    if let Some(src) = source.as_deref() {
      *source = Some(Cow::Owned(relocator.from_portable_str(src).into_owned()));
    }
  }
  Some(SourceMap::from_parts(parts))
}

fn write_plugin_idx(e: &mut Encoder, idx: PluginIdx) {
  e.u32(idx.raw());
}

fn read_plugin_idx(d: &mut Decoder) -> Option<PluginIdx> {
  Some(PluginIdx::from_raw(d.u32()?))
}

fn write_sourcemap_element(
  e: &mut Encoder,
  element: &SourcemapChainElement,
  relocator: &CachePathRelocator,
) {
  match element {
    SourcemapChainElement::Transform((plugin_idx, map)) => {
      e.u8(0);
      write_plugin_idx(e, *plugin_idx);
      write_sourcemap(e, map, relocator);
    }
    // The map of a native MagicString is generated now and saved as a plain transform map, so a
    // reuse does not need the MagicString. The module task saves it on a Tokio thread, so waiting
    // for the sourcemap worker that may generate the same map is fine there.
    SourcemapChainElement::MagicString((plugin_idx, pending)) => {
      e.u8(0);
      write_plugin_idx(e, *plugin_idx);
      write_sourcemap(e, pending.get(), relocator);
    }
    SourcemapChainElement::Load(map) => {
      e.u8(1);
      write_sourcemap(e, map, relocator);
    }
    SourcemapChainElement::Omitted { plugin_idx, plugin_name } => {
      e.u8(2);
      write_plugin_idx(e, *plugin_idx);
      e.str(plugin_name);
    }
    SourcemapChainElement::Null { plugin_idx, original_content } => {
      e.u8(3);
      write_plugin_idx(e, *plugin_idx);
      e.str(original_content);
    }
  }
}

fn read_sourcemap_element(
  d: &mut Decoder,
  relocator: &CachePathRelocator,
) -> Option<SourcemapChainElement> {
  match d.u8()? {
    0 => {
      let plugin_idx = read_plugin_idx(d)?;
      Some(SourcemapChainElement::Transform((plugin_idx, read_sourcemap(d, relocator)?)))
    }
    1 => Some(SourcemapChainElement::Load(read_sourcemap(d, relocator)?)),
    2 => Some(SourcemapChainElement::Omitted {
      plugin_idx: read_plugin_idx(d)?,
      plugin_name: d.str()?.into(),
    }),
    3 => Some(SourcemapChainElement::Null {
      plugin_idx: read_plugin_idx(d)?,
      original_content: d.str()?.into(),
    }),
    _ => None,
  }
}

fn import_kind_tag(kind: ImportKind) -> u8 {
  match kind {
    ImportKind::Import => 0,
    ImportKind::DynamicImport => 1,
    ImportKind::Require => 2,
    ImportKind::AtImport => 3,
    ImportKind::UrlImport => 4,
    ImportKind::NewUrl => 5,
    ImportKind::HotAccept => 6,
  }
}

fn import_kind_from_tag(tag: u8) -> Option<ImportKind> {
  Some(match tag {
    0 => ImportKind::Import,
    1 => ImportKind::DynamicImport,
    2 => ImportKind::Require,
    3 => ImportKind::AtImport,
    4 => ImportKind::UrlImport,
    5 => ImportKind::NewUrl,
    6 => ImportKind::HotAccept,
    _ => return None,
  })
}

fn write_attributes(e: &mut Encoder, attributes: &ImportAttributes) {
  let entries: Vec<_> = attributes.iter().collect();
  e.seq(entries.into_iter(), |e, (key, value)| {
    e.str(key);
    e.str(value);
  });
}

fn read_attributes(d: &mut Decoder) -> Option<ImportAttributes> {
  let entries = d.seq(|d| Some((d.string()?, d.string()?)))?;
  Some(ImportAttributes::from_entries(entries))
}

fn write_def_format_from(e: &mut Encoder, value: DefFormatFrom) {
  match value {
    DefFormatFrom::Id => e.u8(0),
    DefFormatFrom::IdWithoutQuery => e.u8(1),
    DefFormatFrom::Fixed(format) => {
      e.u8(2);
      e.u8(match format {
        ModuleDefFormat::Unknown => 0,
        ModuleDefFormat::Cjs => 1,
        ModuleDefFormat::Cts => 2,
        ModuleDefFormat::CjsPackageJson => 3,
        ModuleDefFormat::EsmMjs => 4,
        ModuleDefFormat::EsmMts => 5,
        ModuleDefFormat::EsmPackageJson => 6,
      });
    }
  }
}

fn read_def_format_from(d: &mut Decoder) -> Option<DefFormatFrom> {
  Some(match d.u8()? {
    0 => DefFormatFrom::Id,
    1 => DefFormatFrom::IdWithoutQuery,
    2 => DefFormatFrom::Fixed(match d.u8()? {
      0 => ModuleDefFormat::Unknown,
      1 => ModuleDefFormat::Cjs,
      2 => ModuleDefFormat::Cts,
      3 => ModuleDefFormat::CjsPackageJson,
      4 => ModuleDefFormat::EsmMjs,
      5 => ModuleDefFormat::EsmMts,
      6 => ModuleDefFormat::EsmPackageJson,
      _ => return None,
    }),
    _ => return None,
  })
}

fn write_saved_resolved_id(
  e: &mut Encoder,
  value: &SavedResolvedId,
  relocator: &CachePathRelocator,
  references_outside_cwd: &mut bool,
) {
  if !value.external.is_external() && relocator.is_outside_cwd_abs(value.id.raw_id()) {
    *references_outside_cwd = true;
  }
  if value.package_json_path.as_deref().is_some_and(|p| relocator.is_outside_cwd_abs(p)) {
    *references_outside_cwd = true;
  }
  write_def_format_from(e, value.module_def_format);
  write_relocated_str(e, relocator, value.id.raw_id());
  // Saved resolves are read before the source phase rewrite, so the suffix holds only the import
  // attributes. A restore runs the rewrite again.
  debug_assert!(!value.id.is_source_phase());
  e.str(value.id.raw_id_suffix());
  write_attributes(e, &value.attributes);
  e.u8(match value.external {
    ResolvedExternal::Bool(false) => 0,
    ResolvedExternal::Bool(true) => 1,
    ResolvedExternal::Absolute => 2,
    ResolvedExternal::Relative => 3,
  });
  e.opt(value.normalize_external_id, Encoder::bool);
  write_opt_relocated_str(e, relocator, value.package_json_path.as_deref());
  e.opt(value.side_effects, write_hook_side_effects);
  e.bool(value.is_external_without_side_effects);
  e.opt(value.js_meta.as_deref(), write_js_meta);
  e.bool(value.is_file);
}

fn read_saved_resolved_id(
  d: &mut Decoder,
  relocator: &CachePathRelocator,
) -> Option<SavedResolvedId> {
  let module_def_format = read_def_format_from(d)?;
  let raw_id = read_relocated_str(d, relocator)?;
  let attributes_suffix = d.str()?;
  Some(SavedResolvedId {
    module_def_format,
    id: ModuleId::from_raw_parts(&raw_id, attributes_suffix),
    attributes: read_attributes(d)?,
    external: match d.u8()? {
      0 => ResolvedExternal::Bool(false),
      1 => ResolvedExternal::Bool(true),
      2 => ResolvedExternal::Absolute,
      3 => ResolvedExternal::Relative,
      _ => return None,
    },
    normalize_external_id: d.opt(Decoder::bool)?,
    package_json_path: d.opt(|d| read_relocated_str(d, relocator))?,
    side_effects: d.opt(read_hook_side_effects)?,
    is_external_without_side_effects: d.bool()?,
    js_meta: d.opt(|d| read_js_meta(d).map(Arc::new))?,
    is_file: d.bool()?,
  })
}

fn write_log_level(e: &mut Encoder, level: LogLevel) {
  e.u8(match level {
    LogLevel::Silent => 0,
    LogLevel::Warn => 1,
    LogLevel::Info => 2,
    LogLevel::Debug => 3,
  });
}

fn read_log_level(d: &mut Decoder) -> Option<LogLevel> {
  Some(match d.u8()? {
    0 => LogLevel::Silent,
    1 => LogLevel::Warn,
    2 => LogLevel::Info,
    3 => LogLevel::Debug,
    _ => return None,
  })
}

fn write_emitted_asset(e: &mut Encoder, asset: &EmittedAsset, relocator: &CachePathRelocator) {
  // Every field, so that a new field does not compile until it is saved too.
  let EmittedAsset { name, original_file_name, file_name, source, immutable } = asset;
  e.opt_str(name.as_deref());
  write_opt_relocated_str(e, relocator, original_file_name.as_deref());
  e.opt_str(file_name.as_deref());
  write_str_or_bytes(e, source);
  e.bool(*immutable);
}

fn read_emitted_asset(d: &mut Decoder, relocator: &CachePathRelocator) -> Option<EmittedAsset> {
  Some(EmittedAsset {
    name: d.opt_string()?,
    original_file_name: d.opt(|d| read_relocated_str(d, relocator))?,
    file_name: d.opt(|d| d.str().map(ArcStr::from))?,
    source: read_str_or_bytes(d)?,
    immutable: d.bool()?,
  })
}

fn write_preserve_entry_signatures(e: &mut Encoder, value: PreserveEntrySignatures) {
  e.u8(match value {
    PreserveEntrySignatures::AllowExtension => 0,
    PreserveEntrySignatures::Strict => 1,
    PreserveEntrySignatures::ExportsOnly => 2,
    PreserveEntrySignatures::False => 3,
  });
}

fn read_preserve_entry_signatures(d: &mut Decoder) -> Option<PreserveEntrySignatures> {
  Some(match d.u8()? {
    0 => PreserveEntrySignatures::AllowExtension,
    1 => PreserveEntrySignatures::Strict,
    2 => PreserveEntrySignatures::ExportsOnly,
    3 => PreserveEntrySignatures::False,
    _ => return None,
  })
}

fn write_log(e: &mut Encoder, log: &Log, relocator: &CachePathRelocator) {
  e.str(&log.message);
  write_opt_relocated_str(e, relocator, log.id.as_deref());
  e.opt_str(log.code.as_deref());
  write_opt_relocated_str(e, relocator, log.exporter.as_deref());
  e.opt_str(log.binding.as_deref());
  e.opt_str(log.plugin.as_deref());
  e.opt(log.loc.as_ref(), |e, loc| {
    e.u32(loc.line);
    e.u32(loc.column);
    write_opt_relocated_str(e, relocator, loc.file.as_deref());
  });
  e.opt(log.pos, Encoder::u32);
  e.opt(log.ids.as_ref(), |e, ids| {
    e.seq(ids.iter(), |e, id| write_relocated_str(e, relocator, id));
  });
}

fn read_log(d: &mut Decoder, relocator: &CachePathRelocator) -> Option<Log> {
  Some(Log {
    message: d.string()?,
    id: d.opt(|d| read_relocated_str(d, relocator))?,
    code: d.opt_string()?,
    exporter: d.opt(|d| read_relocated_str(d, relocator))?,
    binding: d.opt_string()?,
    plugin: d.opt_string()?,
    loc: d.opt(|d| {
      Some(LogLocation {
        line: d.u32()?,
        column: d.u32()?,
        file: d.opt(|d| read_relocated_str(d, relocator))?,
      })
    })?,
    pos: d.opt(Decoder::u32)?,
    ids: d.opt(|d| d.seq(|d| read_relocated_str(d, relocator)))?,
    ..Default::default()
  })
}

fn write_action(
  e: &mut Encoder,
  action: &RecordedAction,
  relocator: &CachePathRelocator,
  references_outside_cwd: &mut bool,
) {
  match action {
    RecordedAction::WatchFile(path) => {
      if relocator.is_outside_cwd_abs(path) {
        *references_outside_cwd = true;
      }
      e.u8(0);
      write_relocated_str(e, relocator, path);
    }
    RecordedAction::TransformDependency(path) => {
      if relocator.is_outside_cwd_abs(path) {
        *references_outside_cwd = true;
      }
      e.u8(1);
      write_relocated_str(e, relocator, path);
    }
    RecordedAction::EmitFile { file, fn_asset_filename, fn_sanitized_file_name } => {
      e.u8(2);
      write_emitted_asset(e, file, relocator);
      e.opt_str(fn_asset_filename.as_deref());
      e.opt_str(fn_sanitized_file_name.as_deref());
    }
    RecordedAction::EmitChunk(chunk) => {
      if relocator.is_outside_cwd_abs(&chunk.id) {
        *references_outside_cwd = true;
      }
      e.u8(4);
      e.opt_str(chunk.name.as_deref());
      e.opt_str(chunk.file_name.as_deref());
      write_relocated_str(e, relocator, &chunk.id);
      write_opt_relocated_str(e, relocator, chunk.importer.as_deref());
      e.opt(chunk.preserve_entry_signatures, write_preserve_entry_signatures);
    }
    RecordedAction::EmitPrebuiltChunk(chunk) => {
      let EmittedPrebuiltChunk {
        file_name,
        immutable,
        name,
        code,
        exports,
        map,
        sourcemap_filename,
        facade_module_id,
        is_entry,
        is_dynamic_entry,
      } = chunk;
      e.u8(5);
      e.str(file_name);
      e.opt_str(name.as_deref());
      e.str(code);
      e.seq(exports.iter(), |e, export| e.str(export));
      e.opt(map.as_ref(), |e, map| write_sourcemap(e, map, relocator));
      e.opt_str(sourcemap_filename.as_deref());
      write_opt_relocated_str(e, relocator, facade_module_id.as_deref());
      e.bool(*is_entry);
      e.bool(*is_dynamic_entry);
      e.bool(*immutable);
    }
    RecordedAction::AssociateModuleWithFileRef { module_id, reference_id } => {
      e.u8(6);
      write_relocated_str(e, relocator, module_id);
      e.str(reference_id);
    }
    RecordedAction::Log { level, log } => {
      e.u8(7);
      write_log_level(e, *level);
      write_log(e, log, relocator);
    }
    RecordedAction::JsLog { level, json } => {
      e.u8(8);
      write_log_level(e, *level);
      e.str(json);
    }
    RecordedAction::RustModuleMeta { module_id, key, value } => {
      e.u8(9);
      write_relocated_str(e, relocator, module_id);
      e.str(key);
      e.bytes(value);
    }
  }
}

fn read_action(d: &mut Decoder, relocator: &CachePathRelocator) -> Option<RecordedAction> {
  Some(match d.u8()? {
    0 => RecordedAction::WatchFile(read_relocated_str(d, relocator)?.into()),
    1 => RecordedAction::TransformDependency(read_relocated_str(d, relocator)?.into()),
    2 => RecordedAction::EmitFile {
      file: read_emitted_asset(d, relocator)?,
      fn_asset_filename: d.opt_string()?,
      fn_sanitized_file_name: d.opt_string()?,
    },
    4 => RecordedAction::EmitChunk(EmittedChunk {
      name: d.opt(|d| d.str().map(ArcStr::from))?,
      file_name: d.opt(|d| d.str().map(ArcStr::from))?,
      id: read_relocated_str(d, relocator)?,
      importer: d.opt(|d| read_relocated_str(d, relocator))?,
      preserve_entry_signatures: d.opt(read_preserve_entry_signatures)?,
    }),
    5 => RecordedAction::EmitPrebuiltChunk(EmittedPrebuiltChunk {
      file_name: d.str()?.into(),
      name: d.opt(|d| d.str().map(ArcStr::from))?,
      code: d.string()?,
      exports: d.seq(Decoder::string)?,
      map: d.opt(|d| read_sourcemap(d, relocator))?,
      sourcemap_filename: d.opt_string()?,
      facade_module_id: d.opt(|d| read_relocated_str(d, relocator).map(ArcStr::from))?,
      is_entry: d.bool()?,
      is_dynamic_entry: d.bool()?,
      immutable: d.bool()?,
    }),
    6 => RecordedAction::AssociateModuleWithFileRef {
      module_id: read_relocated_str(d, relocator)?.into(),
      reference_id: d.str()?.into(),
    },
    7 => RecordedAction::Log { level: read_log_level(d)?, log: read_log(d, relocator)? },
    8 => RecordedAction::JsLog { level: read_log_level(d)?, json: d.string()? },
    9 => RecordedAction::RustModuleMeta {
      module_id: read_relocated_str(d, relocator)?.into(),
      key: d.str()?.into(),
      value: d.bytes()?.into(),
    },
    _ => return None,
  })
}

#[cfg(test)]
mod tests {
  use std::{path::Path, sync::Arc};

  use rolldown_common::{
    ImportAttributes, ImportKind, JsModuleMeta, JsModuleMetaEntry, ModuleId, ModuleType,
    ResolvedExternal, SourcemapChainElement, StrOrBytes, bundler_options::CachePathRelocator,
    side_effects::HookSideEffects,
  };
  use rolldown_plugin::RecordedAction;
  use rolldown_sourcemap::SourceMap;

  use super::{DefFormatFrom, SavedResolve, SavedResolvedId, SavedResult};

  fn meta(entries: &[(&str, Option<&str>)]) -> JsModuleMeta {
    JsModuleMeta::new(
      entries
        .iter()
        .map(|(key, json)| JsModuleMetaEntry {
          key: (*key).to_string(),
          json: json.map(ToString::to_string),
        })
        .collect(),
    )
  }

  #[test]
  fn meta_and_rust_module_meta_are_the_same_after_encode_and_decode() {
    let own = meta(&[("icons", Some(r#"["home",{"n":1}]"#)), ("cleared", None)]);
    let resolved = meta(&[("from", Some(r#""a.js""#))]);
    let saved = SavedResult {
      source: StrOrBytes::Str("export {}".to_string()),
      module_type: ModuleType::Js,
      hook_side_effects: Some(HookSideEffects::False),
      js_meta: own.clone(),
      sourcemap_chain: vec![],
      declared_module_size: Some(4096),
      is_read_from_disk: true,
      resolved: vec![SavedResolve {
        specifier: "./b.js".to_string(),
        kind: ImportKind::Import,
        attributes: ImportAttributes::default(),
        resolved: Some(SavedResolvedId {
          module_def_format: DefFormatFrom::Id,
          id: ModuleId::new("/src/b.js"),
          attributes: ImportAttributes::default(),
          external: ResolvedExternal::Bool(false),
          normalize_external_id: None,
          package_json_path: None,
          side_effects: Some(HookSideEffects::NoTreeshake),
          is_external_without_side_effects: false,
          js_meta: Some(Arc::new(resolved.clone())),
          is_file: true,
        }),
      }],
      actions: vec![RecordedAction::RustModuleMeta {
        module_id: "/src/b.js".into(),
        key: "my-plugin".into(),
        // Not valid UTF-8: a value is bytes, not text.
        value: [0, 255, 1].as_slice().into(),
      }],
      resolve_actions: vec![RecordedAction::RustModuleMeta {
        module_id: "/src/a.js".into(),
        key: "empty".into(),
        value: [].as_slice().into(),
      }],
    };
    let relocator = CachePathRelocator::new(Path::new("/src"));
    let encoded = saved.encode(&relocator);
    assert!(!encoded.references_outside_cwd);
    let decoded = SavedResult::decode(&encoded.bytes, &relocator).expect("should decode");
    assert_eq!(decoded.js_meta, own);
    assert_eq!(decoded.declared_module_size, Some(4096));
    let restored = decoded.resolved[0].resolved.as_ref().expect("a resolve result");
    assert_eq!(restored.js_meta.as_deref(), Some(&resolved));
    assert_eq!(restored.side_effects, Some(HookSideEffects::NoTreeshake));
    assert!(restored.is_file);
    assert_eq!(format!("{:?}", decoded.actions), format!("{:?}", saved.actions));
    assert_eq!(format!("{:?}", decoded.resolve_actions), format!("{:?}", saved.resolve_actions));
  }

  #[test]
  fn relocates_paths_and_sourcemaps_across_cwds() {
    let relocator_a = CachePathRelocator::new(Path::new("/tmp/worktree-a"));
    let relocator_b = CachePathRelocator::new(Path::new("/Users/ci/worktree-b"));

    let map = SourceMap::new(
      Some("/tmp/worktree-a/src/a.js".into()),
      vec![],
      Some("/tmp/worktree-a".into()),
      vec![Some("/tmp/worktree-a/src/a.ts".into()), Some("virtual.ts".into())],
      vec![Some("export const x = 1;".into()), None],
      Box::new([]),
      None,
    );
    let saved = SavedResult {
      source: StrOrBytes::Str("export const x = 1;".to_string()),
      module_type: ModuleType::Js,
      hook_side_effects: None,
      js_meta: JsModuleMeta::default(),
      sourcemap_chain: vec![SourcemapChainElement::Load(map)],
      declared_module_size: None,
      is_read_from_disk: true,
      resolved: vec![SavedResolve {
        specifier: "./b.js".to_string(),
        kind: ImportKind::Import,
        attributes: ImportAttributes::default(),
        resolved: Some(SavedResolvedId {
          module_def_format: DefFormatFrom::Id,
          id: ModuleId::new("/tmp/worktree-a/src/b.js"),
          attributes: ImportAttributes::default(),
          external: ResolvedExternal::Bool(false),
          normalize_external_id: None,
          package_json_path: Some("/tmp/worktree-a/package.json".to_string()),
          side_effects: None,
          is_external_without_side_effects: false,
          js_meta: None,
          is_file: true,
        }),
      }],
      actions: vec![
        RecordedAction::WatchFile("/tmp/worktree-a/theme.json".into()),
        RecordedAction::TransformDependency("/tmp/worktree-a/theme.json".into()),
        RecordedAction::RustModuleMeta {
          module_id: "/tmp/worktree-a/src/a.js".into(),
          key: "builtin:vite-reporter".into(),
          value: [1u8].as_slice().into(),
        },
      ],
      resolve_actions: vec![],
    };

    let encoded = saved.encode(&relocator_a);
    assert!(!encoded.references_outside_cwd);
    assert!(
      !String::from_utf8_lossy(&encoded.bytes).contains("/tmp/worktree-a"),
      "encoded bytes must not retain the original cwd"
    );

    let decoded = SavedResult::decode(&encoded.bytes, &relocator_b).expect("should decode");
    let restored = decoded.resolved[0].resolved.as_ref().expect("resolved id");
    assert_eq!(restored.id.as_str(), "/Users/ci/worktree-b/src/b.js");
    assert_eq!(restored.package_json_path.as_deref(), Some("/Users/ci/worktree-b/package.json"));

    let SourcemapChainElement::Load(restored_map) = &decoded.sourcemap_chain[0] else {
      panic!("expected load sourcemap");
    };
    assert_eq!(restored_map.get_file(), Some("/Users/ci/worktree-b/src/a.js"));
    assert_eq!(restored_map.get_source_root(), Some("/Users/ci/worktree-b"));
    assert_eq!(
      restored_map.get_sources().collect::<Vec<_>>(),
      vec![Some("/Users/ci/worktree-b/src/a.ts"), Some("virtual.ts")]
    );
    assert_eq!(
      format!("{:?}", decoded.actions),
      format!(
        "{:?}",
        vec![
          RecordedAction::WatchFile("/Users/ci/worktree-b/theme.json".into()),
          RecordedAction::TransformDependency("/Users/ci/worktree-b/theme.json".into()),
          RecordedAction::RustModuleMeta {
            module_id: "/Users/ci/worktree-b/src/a.js".into(),
            key: "builtin:vite-reporter".into(),
            value: [1u8].as_slice().into(),
          },
        ]
      )
    );
  }
}
