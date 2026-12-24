use core::cmp::PartialEq;
use std::{
  borrow::Cow,
  path::{Path, PathBuf},
  sync::OnceLock,
};

use crate::{
  ChunkIdx, ChunkKind, FilenameTemplate, ImportRecordIdx, ModuleIdx, ModuleTable, NamedImport,
  NormalModule, NormalizedBundlerOptions, OutputExports, PreserveEntrySignatures,
  RenderedConcatenatedModuleParts, RollupPreRenderedChunk, RuntimeHelper, SymbolRef,
  chunk::types::{
    chunk_debug_info::ChunkDebugInfo, chunk_reason_type::ChunkReasonType, module_group::ModuleGroup,
  },
};
pub mod chunk_table;
pub mod types;

use arcstr::ArcStr;
use oxc_str::CompactStr;
use rolldown_std_utils::{path_buf_to_slash, relative_path_to_slash};
use rolldown_utils::{
  BitSet, concat_string,
  dashmap::FxDashMap,
  hash_placeholder::HashPlaceholderGenerator,
  indexmap::{FxIndexMap, FxIndexSet},
  make_unique_name::make_unique_name,
};
use rustc_hash::FxHashMap;
use sugar_path::SugarPath;

use self::types::{
  cross_chunk_import_item::CrossChunkImportItem, preliminary_filename::PreliminaryFilename,
  static_import::StaticImport,
};

bitflags::bitflags! {
  #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct ChunkMeta: u8 {
        /// `true` if the chunk is dynamic imported by other modules, it would be treated as a dynamic entry if it
        /// is not a user defined entry point.
        const DynamicImported = 1;
        const UserDefinedEntry = 1 << 1;
        /// `true` if the chunk was emitted via `this.emitFile({ type: 'chunk' })`
        const EmittedChunk = 1 << 2;
    }
}

/// Tracks post-optimization operations applied to chunks during code splitting.
/// A chunk present in the map has been removed and merged into another chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostChunkOptimizationOperation {
  /// The chunk has been removed and merged into another chunk.
  /// e.g., a dynamic chunk merged into a common chunk or user-defined entry chunk.
  Removed,
  /// The chunk has been removed, but its exports should be preserved in the target chunk.
  /// e.g., an emitted chunk with `preserveEntrySignatures: 'allow-extension'` merged into
  /// a manual chunks group - all exports should be preserved even though the original
  /// emitted chunk is removed.
  RemovedWithPreservedExports,
}

impl ChunkMeta {
  #[inline]
  pub fn is_pure_user_defined_entry(&self) -> bool {
    *self == ChunkMeta::UserDefinedEntry
  }
}

#[derive(Debug, Default)]
pub struct Chunk {
  pub exec_order: u32,
  pub kind: ChunkKind,
  pub modules: Vec<ModuleIdx>,
  pub name: Option<ArcStr>,
  // emitted chunk specified filename, used to generate chunk filename
  pub file_name: Option<ArcStr>,
  // emitted chunk corresponding reference_id, used to `PluginContext#getFileName` to search the emitted chunk name
  pub pre_rendered_chunk: Option<RollupPreRenderedChunk>,
  pub preliminary_filename: Option<PreliminaryFilename>,
  pub preliminary_sourcemap_filename: Option<PreliminaryFilename>,
  pub absolute_preliminary_filename: Option<String>,
  pub canonical_names: FxHashMap<SymbolRef, CompactStr>,
  /// For mixed-mode externals: maps external `namespace_ref` to the node-mode binding name.
  /// Only populated when an external has both ESM and non-ESM importers needing interop.
  pub node_mode_external_ns_names: FxHashMap<SymbolRef, CompactStr>,
  /// For IIFE/UMD externals that need both `__toESM` interop and raw access (e.g. non-entry
  /// `__reExport`): maps external `namespace_ref` to the raw wrapper parameter name so
  /// `__toESM` binds to a separate `let` instead of overwriting the parameter.
  pub raw_external_ns_names: FxHashMap<SymbolRef, CompactStr>,
  pub node_require_factory: Option<(CompactStr, OnceLock<Option<ModuleIdx>>)>,
  // Sorted by Chunk#exec_order of the imported chunks
  pub cross_chunk_imports: Vec<ChunkIdx>,
  pub cross_chunk_dynamic_imports: Vec<ChunkIdx>,
  pub dynamic_imports_from_external_modules: Vec<ModuleIdx>,
  pub bits: BitSet,
  pub imports_from_other_chunks: FxIndexMap<ChunkIdx, Vec<CrossChunkImportItem>>,
  // Only meaningful for cjs format
  pub require_binding_names_for_other_chunks: FxHashMap<ChunkIdx, String>,
  /// The first element of tuple is module idx of external module
  /// the second element is the related named import of external module.
  /// The second `ModuleIdx` is the importer of the named import. Its module format decides the
  /// interop of the import.
  pub direct_imports_from_external_modules: Vec<(ModuleIdx, Vec<(ModuleIdx, NamedImport)>)>,
  /// Used for cjs, umd, iife
  /// The module directly imported symbol actually came from external modules.
  pub import_symbol_from_external_modules: FxIndexSet<ModuleIdx>,
  /// The exports of the chunk: each canonical symbol and its export names. Other chunks import the
  /// first name.
  pub exports_to_other_chunks: FxHashMap<SymbolRef, Vec<CompactStr>>,
  pub input_base: ArcStr,
  pub debug_info: Vec<ChunkDebugInfo>,
  pub chunk_reason_type: Box<ChunkReasonType>,
  pub preserve_entry_signature: Option<PreserveEntrySignatures>,
  pub depended_runtime_helper: RuntimeHelper,
  /// The externals that this entry chunk re-exports at entry level, sorted by exec order.
  /// See `internal-docs/external-star-exports/implementation.md`.
  pub entry_level_external_module_idx: Vec<ModuleIdx>,
  /// Ordered chunk imports and external import candidates for rendering, including direct external
  /// imports, entry-level external re-exports, and the local require factory.
  pub static_imports: Vec<StaticImport>,
  pub body_external_imports: Vec<ModuleIdx>,
  pub insert_map: FxHashMap<ModuleIdx, Vec<(ModuleIdx, ImportRecordIdx)>>,
  pub remove_map: FxHashMap<ModuleIdx, Vec<ImportRecordIdx>>,
  /// The init calls that a wrapped importer keeps, because an import cycle can run its body early.
  /// The module in `insert_map` gets a copy of the bare call.
  pub copy_map: FxHashMap<ModuleIdx, Vec<ImportRecordIdx>>,
  /// The deferred groups of the chunk (`GenerateStage::group_deferred_modules`).
  pub module_groups: Vec<ModuleGroup>,
  /// The parts of each root and member of a deferred group, from its finalizer.
  pub module_idx_to_render_concatenated_module:
    FxHashMap<ModuleIdx, RenderedConcatenatedModuleParts>,
  /// Pre-computed export mode for the chunk
  pub output_exports: OutputExports,
  /// Private copies of runtime helper functions, printed at the top of this file.
  pub local_runtime_helpers: Vec<LocalRuntimeHelper>,
}

/// One runtime statement that a file prints itself instead of importing it.
#[derive(Debug, Clone)]
pub struct LocalRuntimeHelper {
  pub symbol: SymbolRef,
  pub name: CompactStr,
  pub source: CompactStr,
}

impl Chunk {
  pub fn has_local_runtime_helper(&self, symbol: SymbolRef) -> bool {
    self.local_runtime_helpers.iter().any(|helper| helper.symbol == symbol)
  }

  /// The local helper declarations with the names that this chunk gives them.
  pub fn render_local_runtime_helpers(&self) -> Option<String> {
    if self.local_runtime_helpers.is_empty() {
      return None;
    }
    let mut out = String::new();
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    for helper in &self.local_runtime_helpers {
      let mut rest = helper.source.as_str();
      while let Some(start) = rest.find(is_ident) {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(|c| !is_ident(c)).unwrap_or(rest.len());
        let word = &rest[..end];
        let name = self
          .local_runtime_helpers
          .iter()
          .find(|h| h.name == word)
          .and_then(|h| self.canonical_names.get(&h.symbol))
          .map_or(word, |name| name.as_str());
        out.push_str(name);
        rest = &rest[end..];
      }
      out.push_str(rest);
      out.push('\n');
    }
    Some(out)
  }

  pub fn node_require_import(&self) -> Option<(ModuleIdx, &str)> {
    let (name, module) = self.node_require_factory.as_ref()?;
    Some((module.get().copied().flatten()?, name.as_str()))
  }

  pub fn is_entry_level_external(&self, external_idx: ModuleIdx) -> bool {
    self.entry_level_external_module_idx.contains(&external_idx)
  }

  pub fn new(
    name: Option<ArcStr>,
    file_name: Option<ArcStr>,
    bits: BitSet,
    modules: Vec<ModuleIdx>,
    kind: ChunkKind,
    input_base: ArcStr,
    preserve_entry_signature: Option<PreserveEntrySignatures>,
  ) -> Self {
    Self {
      exec_order: u32::MAX,
      modules,
      name,
      file_name,
      bits,
      kind,
      input_base,
      preserve_entry_signature,
      ..Self::default()
    }
  }

  pub fn import_path_for(&self, importee: &Chunk) -> String {
    let importee_filename = importee
      .absolute_preliminary_filename
      .as_ref()
      .expect("importee chunk should have absolute_preliminary_filename");
    let import_path = self.relative_path_for(importee_filename.as_path());
    if import_path.starts_with("../") { import_path } else { concat_string!("./", import_path) }
  }

  pub fn relative_path_for(&self, target: &Path) -> String {
    let source_dir = self
      .absolute_preliminary_filename
      .as_ref()
      .expect("chunk should have absolute_preliminary_filename")
      .as_path()
      .parent()
      .expect("absolute_preliminary_filename should have a parent directory");
    relative_path_to_slash(target, source_dir)
  }

  pub async fn filename_template(
    &self,
    options: &NormalizedBundlerOptions,
    rollup_pre_rendered_chunk: &RollupPreRenderedChunk,
  ) -> anyhow::Result<FilenameTemplate> {
    // https://github.com/rollup/rollup/blob/061a0387c8654222620f602471d66afd3c582048/src/Chunk.ts?plain=1#L526-L529
    // Emitted chunks should always use chunk_filenames, not entry_filenames
    let is_entry = matches!(self.kind, ChunkKind::EntryPoint { meta, .. } if meta.contains(ChunkMeta::UserDefinedEntry) && !meta.contains(ChunkMeta::EmittedChunk))
      || options.preserve_modules;

    let ret = if is_entry {
      options.entry_filenames.call(rollup_pre_rendered_chunk).await?
    } else {
      options.chunk_filenames.call(rollup_pre_rendered_chunk).await?
    };

    let pattern_name = if is_entry { "output.entryFileNames" } else { "output.chunkFileNames" };

    Ok(FilenameTemplate::new(ret, pattern_name))
  }

  pub async fn generate_preliminary_filename(
    &self,
    options: &NormalizedBundlerOptions,
    rollup_pre_rendered_chunk: &RollupPreRenderedChunk,
    chunk_name: &ArcStr,
    hash_placeholder_generator: &mut HashPlaceholderGenerator,
    used_name_counts: &FxDashMap<ArcStr, u32>,
  ) -> anyhow::Result<PreliminaryFilename> {
    if let Some(file) = &options.file {
      let basename = PathBuf::from(file)
        .file_name()
        .expect("The file should have basename")
        .to_string_lossy()
        .to_string();
      return Ok(PreliminaryFilename::new(basename.into(), None));
    }
    if let Some(file_name) = &self.file_name {
      return Ok(PreliminaryFilename::new(file_name.clone(), None));
    }

    let filename_template = self.filename_template(options, rollup_pre_rendered_chunk).await?;
    let has_hash_pattern = filename_template.has_hash_pattern();

    let mut hash_placeholder = has_hash_pattern.then_some(vec![]);
    let hash_replacer = has_hash_pattern.then(|| {
      let pattern_name = filename_template.pattern_name();
      |len: Option<usize>| {
        let hash = hash_placeholder_generator.generate(len, pattern_name)?;
        if let Some(hash_placeholder) = hash_placeholder.as_mut() {
          hash_placeholder.push(hash.clone());
        }
        Ok(hash)
      }
    });
    let chunk_name = self.get_preserve_modules_chunk_name(options, chunk_name.as_str());

    let filename = filename_template
      .render(Some(&chunk_name), Some(options.format.as_str()), None, None, hash_replacer)?
      .into();

    let name = make_unique_name(&filename, used_name_counts);

    Ok(PreliminaryFilename::new(name, hash_placeholder))
  }
  pub async fn generate_preliminary_sourcemap_filename(
    &self,
    options: &NormalizedBundlerOptions,
    rollup_pre_rendered_chunk: &RollupPreRenderedChunk,
    chunk_name: &ArcStr,
    hash_placeholder_generator: &mut HashPlaceholderGenerator,
    used_name_counts: &FxDashMap<ArcStr, u32>,
  ) -> anyhow::Result<Option<PreliminaryFilename>> {
    let Some(sourcemap_filename) = &options.sourcemap_filenames else {
      return Ok(None);
    };
    let sourcemap_filename = sourcemap_filename.call(rollup_pre_rendered_chunk).await?;
    if sourcemap_filename.is_empty() {
      return Ok(None);
    }

    let filename_template = FilenameTemplate::new(sourcemap_filename, "output.sourcemapFileNames");
    let has_hash_pattern = filename_template.has_hash_pattern();

    let mut hash_placeholder = has_hash_pattern.then_some(vec![]);
    let hash_replacer = has_hash_pattern.then(|| {
      let pattern_name = filename_template.pattern_name();
      |len: Option<usize>| {
        let hash = hash_placeholder_generator.generate(len, pattern_name)?;
        if let Some(hash_placeholder) = hash_placeholder.as_mut() {
          hash_placeholder.push(hash.clone());
        }
        Ok(hash)
      }
    });
    let chunk_name = self.get_preserve_modules_chunk_name(options, chunk_name.as_str());
    let chunkhash = self
      .preliminary_filename
      .as_ref()
      .and_then(|filename| filename.hash_placeholder())
      .and_then(|s| s.first())
      .map(String::as_str)
      .unwrap_or("")
      .into();
    let filename = filename_template
      .render(Some(&chunk_name), Some(options.format.as_str()), None, chunkhash, hash_replacer)?
      .into();

    if options.sourcemap.is_none() {
      return Ok(None);
    }

    let name = make_unique_name(&filename, used_name_counts);

    Ok(Some(PreliminaryFilename::new(name, hash_placeholder)))
  }

  fn get_preserve_modules_chunk_name<'a, 'b: 'a>(
    &'b self,
    options: &NormalizedBundlerOptions,
    chunk_name: &'a str,
  ) -> Cow<'a, str> {
    if !options.preserve_modules {
      return Cow::Borrowed(chunk_name);
    }

    // https://github.com/rollup/rollup/blob/99d4bee3277b96b30e871fb471f6c7ed55f94850/src/Chunk.ts?plain=1#L1125-L1126
    // TODO: We need to add `ChunkNames` to module struct
    if let Some(ref name) = self.name {
      return Cow::Borrowed(name.as_str());
    }

    match self.kind {
      // The generate stage already turned the module id into the sanitized relative path.
      ChunkKind::EntryPoint { .. } => Cow::Borrowed(chunk_name),
      // A common chunk (for example one that strict execution order splits off a module's
      // chunk) is named after one of its modules and goes to the virtual directory.
      ChunkKind::Common => Cow::Owned(path_buf_to_slash(
        PathBuf::from(options.virtual_dirname.as_str()).join(chunk_name),
      )),
    }
  }

  pub fn user_defined_entry_module_idx(&self) -> Option<ModuleIdx> {
    match &self.kind {
      ChunkKind::EntryPoint { module, meta, .. } if meta.contains(ChunkMeta::UserDefinedEntry) => {
        Some(*module)
      }
      _ => None,
    }
  }

  pub fn user_defined_entry_module<'module>(
    &self,
    module_table: &'module ModuleTable,
  ) -> Option<&'module NormalModule> {
    self.user_defined_entry_module_idx().and_then(|idx| module_table[idx].as_normal())
  }

  pub fn entry_module_idx(&self) -> Option<ModuleIdx> {
    match &self.kind {
      ChunkKind::EntryPoint { module, .. } => Some(*module),
      ChunkKind::Common => None,
    }
  }

  pub fn entry_module<'module>(
    &self,
    module_table: &'module ModuleTable,
  ) -> Option<&'module NormalModule> {
    self.entry_module_idx().and_then(|idx| module_table[idx].as_normal())
  }

  pub fn is_user_defined_entry(&self) -> bool {
    matches!(&self.kind, ChunkKind::EntryPoint { meta, .. } if meta.contains(ChunkMeta::UserDefinedEntry))
  }

  pub fn is_async_entry(&self) -> bool {
    matches!(&self.kind, ChunkKind::EntryPoint { meta, .. } if meta.contains(ChunkMeta::DynamicImported))
  }
}
