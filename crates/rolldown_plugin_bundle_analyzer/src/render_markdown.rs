use std::fmt::Write;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::{AnalyzeData, ChunkType, ImportType, ModuleData};

/// Render the analyze data as LLM-friendly markdown (inspired by Bun's --metafile-md)
pub fn render_markdown(data: &AnalyzeData) -> String {
  let mut out = String::new();

  // Header
  out.push_str("# Bundle Analysis Report\n\n");
  out.push_str(
    "This report helps identify bundle size issues, dependency bloat, and optimization opportunities.\n\n",
  );

  // Table of Contents
  let suggestions = collect_optimization_suggestions(data);
  out.push_str("## Table of Contents\n\n");
  out.push_str("- [Quick Summary](#quick-summary)\n");
  out.push_str("- [Largest Modules by Rendered Size](#largest-modules-by-rendered-size)\n");
  out.push_str("- [Entry Point Analysis](#entry-point-analysis)\n");
  out.push_str("- [Dependency Chains](#dependency-chains)\n");
  if !suggestions.is_empty() {
    out.push_str("- [Optimization Suggestions](#optimization-suggestions)\n");
  }
  out.push_str("- [Full Module Graph](#full-module-graph)\n");
  out.push_str("- [Raw Data for Searching](#raw-data-for-searching)\n\n");
  out.push_str("---\n\n");

  // Quick Summary
  let total_output_size: usize = data.chunks.iter().map(|c| c.size).sum();
  let total_rendered_size: usize = data.modules.iter().map(|module| module.rendered_size).sum();
  let entry_count = data
    .chunks
    .iter()
    .filter(|c| matches!(c.chunk_type, ChunkType::StaticEntry | ChunkType::DynamicEntry))
    .count();
  let common_count =
    data.chunks.iter().filter(|c| matches!(c.chunk_type, ChunkType::Common)).count();

  out.push_str("## Quick Summary\n\n");
  out.push_str("| Metric | Value |\n");
  out.push_str("|--------|-------|\n");
  writeln!(out, "| Total output size | {} |", format_size(total_output_size)).unwrap();
  writeln!(
    out,
    "| Rendered modules (before minification) | {} |",
    format_size(total_rendered_size)
  )
  .unwrap();
  writeln!(out, "| Input modules | {} |", data.modules.len()).unwrap();
  writeln!(out, "| Entry points | {entry_count} |").unwrap();
  writeln!(out, "| Code-split chunks | {common_count} |").unwrap();
  out.push('\n');

  // Build reverse maps
  // module index → list of modules it imports (derived from importers)
  let mut module_imports: FxHashMap<usize, Vec<usize>> =
    FxHashMap::with_capacity_and_hasher(data.modules.len(), Default::default());
  for (idx, module) in data.modules.iter().enumerate() {
    if let Some(importers) = &module.importers {
      for &importer_idx in importers {
        module_imports.entry(importer_idx).or_default().push(idx);
      }
    }
  }

  let mut largest_modules: Vec<_> = data.modules.iter().collect();
  largest_modules.sort_by_key(|module| std::cmp::Reverse(module.rendered_size));
  render_largest_modules(&mut out, &largest_modules, total_rendered_size);

  // Entry Point Analysis
  render_entry_point_analysis(&mut out, data);

  // Dependency Chains
  render_dependency_chains(&mut out, data);

  // Optimization Suggestions
  if !suggestions.is_empty() {
    render_optimization_suggestions(&mut out, &suggestions);
  }

  // Full Module Graph
  render_full_module_graph(&mut out, data, &module_imports);

  // Raw Data for Searching
  render_raw_data(&mut out, data, &module_imports, &largest_modules);

  out
}

fn render_largest_modules(out: &mut String, modules: &[&ModuleData], total_rendered_size: usize) {
  out.push_str("## Largest Modules by Rendered Size\n\n");
  out.push_str(
    "Rendered size measures module code after tree-shaking, before chunk-level transforms and minification. \
     Percentages use total rendered module bytes across all chunks, not final output size.\n\n",
  );

  out.push_str("| Rendered Bytes | % of Rendered Bytes | Module |\n");
  out.push_str("|----------------|---------------------|--------|\n");
  for module in modules {
    let pct = if total_rendered_size > 0 {
      (module.rendered_size as f64 / total_rendered_size as f64) * 100.0
    } else {
      0.0
    };
    writeln!(out, "| {} | {pct:.1}% | `{}` |", format_size(module.rendered_size), module.path)
      .unwrap();
  }
  out.push('\n');
}

fn render_entry_point_analysis(out: &mut String, data: &AnalyzeData) {
  out.push_str("## Entry Point Analysis\n\n");
  out.push_str("Each entry point and the total code it loads (including shared chunks).\n\n");

  for chunk in &data.chunks {
    if !matches!(chunk.chunk_type, ChunkType::StaticEntry | ChunkType::DynamicEntry) {
      continue;
    }

    let entry_path = chunk.entry_module.and_then(|idx| data.modules.get(idx));

    if let Some(entry_module) = entry_path {
      writeln!(out, "### Entry: `{}`\n", entry_module.path).unwrap();
    } else {
      writeln!(out, "### Entry: `{}`\n", chunk.name).unwrap();
    }

    writeln!(out, "**Output file**: `{}`", chunk.name).unwrap();
    writeln!(out, "**Bundle size**: {}", format_size(chunk.size)).unwrap();

    // Show chunk imports (code-splitting)
    if let Some(imports) = &chunk.imports
      && !imports.is_empty()
    {
      out.push('\n');
      out.push_str("**Loads these chunks** (code-splitting):\n");
      for import in imports {
        if let Some(target) = data.chunks.get(import.target_chunk_index) {
          let kind = match import.import_type {
            ImportType::Static => "import-statement",
            ImportType::Dynamic => "dynamic-import",
          };
          writeln!(out, "- `{}` ({}, {kind})", target.name, format_size(target.size)).unwrap();
        }
      }
    }

    // Bundled modules in this entry
    if !chunk.rendered_modules.is_empty() {
      let mut modules = chunk.rendered_modules.clone();
      modules.sort_by_key(|&(_, bytes)| std::cmp::Reverse(bytes));

      out.push_str("\n**Bundled modules** (sorted by rendered size):\n\n");
      out.push_str("| Rendered Bytes | Module |\n");
      out.push_str("|----------------|--------|\n");
      for (idx, bytes) in modules {
        writeln!(out, "| {} | `{}` |", format_size(bytes), data.modules[idx].path).unwrap();
      }
    }

    out.push('\n');
  }
}

fn render_dependency_chains(out: &mut String, data: &AnalyzeData) {
  out.push_str("## Dependency Chains\n\n");
  out.push_str(
    "For each module, shows what files import it. Use this to understand why a module is included.\n\n",
  );

  // Find modules imported by multiple files
  let mut multi_imported: Vec<(usize, &ModuleData)> = data
    .modules
    .iter()
    .enumerate()
    .filter(|(_, m)| m.importers.as_ref().is_some_and(|i| i.len() >= 2))
    .collect();
  multi_imported.sort_by(|a, b| {
    let count_a = a.1.importers.as_ref().map_or(0, |i| i.len());
    let count_b = b.1.importers.as_ref().map_or(0, |i| i.len());
    count_b.cmp(&count_a)
  });

  if !multi_imported.is_empty() {
    out.push_str("### Most Commonly Imported Modules\n\n");
    out.push_str("Modules imported by many files. Extracting these to shared chunks may help.\n\n");
    out.push_str("| Import Count | Module | Imported By |\n");
    out.push_str("|--------------|--------|-------------|\n");
    for &(_, module) in &multi_imported {
      if let Some(importers) = &module.importers {
        let importer_paths: Vec<&str> =
          importers.iter().filter_map(|&i| data.modules.get(i).map(|m| m.path.as_str())).collect();
        writeln!(
          out,
          "| {} | `{}` | {} |",
          importers.len(),
          module.path,
          importer_paths.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", ")
        )
        .unwrap();
      }
    }
    out.push('\n');
  }
}

struct Suggestion<'a> {
  common_chunk_name: &'a str,
  common_chunk_total_module_size: usize,
  entry_path: &'a str,
  modules: Vec<(&'a str, usize)>,
  total_size: usize,
}

fn collect_optimization_suggestions(data: &AnalyzeData) -> Vec<Suggestion<'_>> {
  // Step 1: Collect static entry chunks with reachability sets
  let static_entries: Vec<(usize, &str, FxHashSet<usize>)> = data
    .chunks
    .iter()
    .enumerate()
    .filter(|(_, c)| matches!(c.chunk_type, ChunkType::StaticEntry))
    .filter_map(|(idx, c)| {
      let reachable = c.reachable_module_indices.as_ref()?;
      let entry_path = c
        .entry_module
        .and_then(|i| data.modules.get(i))
        .map_or(c.name.as_str(), |m| m.path.as_str());
      Some((idx, entry_path, reachable.iter().copied().collect::<FxHashSet<usize>>()))
    })
    .collect();

  if static_entries.is_empty() {
    return Vec::new();
  }

  // Step 2: For each common chunk, find modules reachable by exactly one static entry
  let mut suggestions: Vec<Suggestion> = Vec::new();

  for common_chunk in data.chunks.iter().filter(|c| matches!(c.chunk_type, ChunkType::Common)) {
    let rendered_modules = &common_chunk.rendered_modules;

    // Only consider common chunks shared by multiple static entries
    let reaching_entry_count = static_entries
      .iter()
      .filter(|(_, _, reachable)| rendered_modules.iter().any(|(idx, _)| reachable.contains(idx)))
      .count();
    if reaching_entry_count < 2 {
      continue;
    }

    let common_chunk_total_module_size: usize =
      rendered_modules.iter().map(|&(_, bytes)| bytes).sum();

    // Group modules by the single static entry that reaches them
    let mut by_entry: FxHashMap<usize, Vec<(&str, usize)>> = FxHashMap::default();

    for &(mod_idx, bytes) in rendered_modules {
      let mut reaching_entries: Vec<usize> = Vec::new();
      for &(entry_idx, _, ref reachable) in &static_entries {
        if reachable.contains(&mod_idx) {
          reaching_entries.push(entry_idx);
        }
      }
      if reaching_entries.len() == 1 {
        by_entry.entry(reaching_entries[0]).or_default().push((&data.modules[mod_idx].path, bytes));
      }
    }

    for (entry_idx, mut modules) in by_entry {
      let entry_path = static_entries
        .iter()
        .find(|(idx, _, _)| *idx == entry_idx)
        .map(|(_, path, _)| *path)
        .unwrap_or("unknown");

      modules.sort_by_key(|b| std::cmp::Reverse(b.1));

      let total_size: usize = modules.iter().map(|(_, s)| *s).sum();

      suggestions.push(Suggestion {
        common_chunk_name: &common_chunk.name,
        common_chunk_total_module_size,
        entry_path,
        modules,
        total_size,
      });
    }
  }

  suggestions.sort_by_key(|b| std::cmp::Reverse(b.total_size));
  suggestions
}

fn render_optimization_suggestions(out: &mut String, suggestions: &[Suggestion<'_>]) {
  out.push_str("## Optimization Suggestions\n\n");
  out.push_str("Actionable suggestions to improve bundle efficiency.\n\n");

  for suggestion in suggestions {
    let pct = if suggestion.common_chunk_total_module_size > 0 {
      (suggestion.total_size as f64 / suggestion.common_chunk_total_module_size as f64) * 100.0
    } else {
      0.0
    };

    let level = if pct > 50.0 {
      "HIGH"
    } else if pct >= 30.0 {
      "MEDIUM"
    } else {
      "LOW"
    };

    writeln!(
      out,
      "### [{level}] Common chunk `{}`: {pct:.1}% of rendered bytes only reachable from `{}`\n",
      suggestion.common_chunk_name, suggestion.entry_path,
    )
    .unwrap();

    writeln!(
      out,
      "**{} modules** ({} of {}) in common chunk `{}` are only reachable \
       from entry `{}`. Consider adjusting code splitting configuration to move these \
       modules closer to their entry point.\n",
      suggestion.modules.len(),
      format_size(suggestion.total_size),
      format_size(suggestion.common_chunk_total_module_size),
      suggestion.common_chunk_name,
      suggestion.entry_path,
    )
    .unwrap();

    out.push_str("| Rendered Bytes | Module |\n");
    out.push_str("|----------------|--------|\n");
    for &(path, size) in &suggestion.modules {
      writeln!(out, "| {} | `{path}` |", format_size(size)).unwrap();
    }
    out.push('\n');
  }

  out.push_str("### Tip: Enable `entriesAware` for smarter code splitting\n\n");
  out.push_str(
    "Consider enabling `entriesAware: true` in your `codeSplitting.groups` configuration \
     to let rolldown automatically split chunks based on entry point reachability. \
     See https://rolldown.rs/reference/TypeAlias.CodeSplittingGroup#entriesaware\n\n",
  );
}

fn render_full_module_graph(
  out: &mut String,
  data: &AnalyzeData,
  module_imports: &FxHashMap<usize, Vec<usize>>,
) {
  out.push_str("## Full Module Graph\n\n");
  out.push_str("Complete dependency information for each module.\n\n");

  // Sort modules alphabetically by path for consistent output
  let mut sorted_modules: Vec<(usize, &ModuleData)> = data.modules.iter().enumerate().collect();
  sorted_modules.sort_unstable_by(|a, b| a.1.path.cmp(&b.1.path));

  for &(idx, module) in &sorted_modules {
    writeln!(out, "### `{}`\n", module.path).unwrap();
    writeln!(out, "- **Rendered size**: {}", format_size(module.rendered_size)).unwrap();

    // Imported by
    if let Some(importers) = &module.importers
      && !importers.is_empty()
    {
      let importer_paths: Vec<String> = importers
        .iter()
        .filter_map(|&i| data.modules.get(i).map(|m| format!("`{}`", m.path)))
        .collect();
      writeln!(out, "- **Imported by** ({} files): {}", importers.len(), importer_paths.join(" "))
        .unwrap();
    } else {
      out.push_str("- **Imported by**: (entry point or orphan)\n");
    }

    // Imports
    if let Some(deps) = module_imports.get(&idx)
      && !deps.is_empty()
    {
      out.push_str("- **Imports**:\n");
      for &dep_idx in deps {
        if let Some(dep) = data.modules.get(dep_idx) {
          writeln!(out, "  - `{}`", dep.path).unwrap();
        }
      }
    }

    out.push('\n');
  }
}

fn render_raw_data(
  out: &mut String,
  data: &AnalyzeData,
  module_imports: &FxHashMap<usize, Vec<usize>>,
  largest_modules: &[&ModuleData],
) {
  out.push_str("## Raw Data for Searching\n\n");
  out.push_str("This section contains raw, grep-friendly data. Use these patterns:\n");
  out.push_str("- `[MODULE:` - Find all modules\n");
  out.push_str("- `[RENDERED_BYTES:` - Find rendered size for each module\n");
  out.push_str("- `[IMPORT:` - Find all import relationships\n");
  out.push_str("- `[IMPORTED_BY:` - Find reverse dependencies\n");
  out.push_str("- `[ENTRY:` - Find entry points\n");
  out.push_str("- `[CHUNK:` - Find code-split chunks\n\n");

  // All Modules
  out.push_str("### All Modules\n\n```\n");
  for module in largest_modules {
    writeln!(out, "[MODULE: {}]", module.path).unwrap();
    writeln!(out, "[RENDERED_BYTES: {} = {} bytes]", module.path, module.rendered_size).unwrap();
  }
  out.push_str("```\n\n");

  // All Imports
  let mut sorted_modules: Vec<(usize, &ModuleData)> = data.modules.iter().enumerate().collect();
  sorted_modules.sort_unstable_by(|a, b| a.1.path.cmp(&b.1.path));

  out.push_str("### All Imports\n\n```\n");
  for &(idx, module) in &sorted_modules {
    if let Some(deps) = module_imports.get(&idx) {
      for &dep_idx in deps {
        if let Some(dep) = data.modules.get(dep_idx) {
          writeln!(out, "[IMPORT: {} -> {}]", module.path, dep.path).unwrap();
        }
      }
    }
  }
  out.push_str("```\n\n");

  // Reverse Dependencies
  out.push_str("### Reverse Dependencies (Imported By)\n\n```\n");
  for &(_, module) in &sorted_modules {
    if let Some(importers) = &module.importers {
      for &importer_idx in importers {
        if let Some(importer) = data.modules.get(importer_idx) {
          writeln!(out, "[IMPORTED_BY: {} <- {}]", module.path, importer.path).unwrap();
        }
      }
    }
  }
  out.push_str("```\n\n");

  // Entry Points
  out.push_str("### Entry Points\n\n```\n");
  for chunk in &data.chunks {
    if matches!(chunk.chunk_type, ChunkType::StaticEntry | ChunkType::DynamicEntry) {
      let entry_path = chunk
        .entry_module
        .and_then(|idx| data.modules.get(idx))
        .map_or("unknown", |m| m.path.as_str());
      writeln!(out, "[ENTRY: {} -> {} ({} bytes)]", entry_path, chunk.name, chunk.size).unwrap();
    }
  }
  out.push_str("```\n\n");

  // Chunks
  out.push_str("### Chunks\n\n```\n");
  for chunk in &data.chunks {
    if matches!(chunk.chunk_type, ChunkType::Common) {
      writeln!(out, "[CHUNK: {} ({} bytes)]", chunk.name, chunk.size).unwrap();
    }
  }
  out.push_str("```\n");
}

/// Format a byte size into a human-readable string
fn format_size(bytes: usize) -> String {
  if bytes < 1024 {
    format!("{bytes} B")
  } else if bytes < 1024 * 1024 {
    format!("{:.1} kB", bytes as f64 / 1024.0)
  } else {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;

  use rolldown_common::{Modules, RenderedModule, RenderedModuleCode};

  use super::render_markdown;
  use crate::{AnalyzeData, ChunkData, ChunkType, ModuleData, collect_rendered_modules};

  fn rendered(code: String) -> Arc<RenderedModule> {
    Arc::new(RenderedModule::new(RenderedModuleCode::One(Arc::new(code)), Vec::new(), 0))
  }

  #[test]
  fn module_shares_use_rendered_bytes_across_chunks() {
    let mut modules = vec![
      ModuleData {
        id: "mod-0".into(),
        path: "main.js".into(),
        source_size: 900,
        rendered_size: 0,
        importers: None,
      },
      ModuleData {
        id: "mod-1".into(),
        path: "catalog.js".into(),
        source_size: 500,
        rendered_size: 0,
        importers: None,
      },
    ];
    let indices = [("main.js", 0), ("catalog.js", 1)].into_iter().collect();
    let mut entry = |name: &str, rendered: Modules| ChunkData {
      id: format!("chunk-{name}"),
      name: name.into(),
      size: 40,
      chunk_type: ChunkType::StaticEntry,
      module_indices: None,
      rendered_modules: collect_rendered_modules(&rendered, &indices, &mut modules),
      entry_module: None,
      imports: None,
      reachable_module_indices: None,
    };
    let chunks = vec![
      entry(
        "main.js",
        Modules {
          keys: vec!["catalog.js".into(), "main.js".into()],
          values: vec![rendered("é".repeat(100)), rendered("a".repeat(100))],
        },
      ),
      entry(
        "other.js",
        Modules { keys: vec!["catalog.js".into()], values: vec![rendered("b".repeat(100))] },
      ),
    ];
    let data = AnalyzeData { meta: None, chunks, modules };

    let report = render_markdown(&data);
    assert!(report.contains("| Total output size | 80 B |"));
    assert!(report.contains("| Rendered modules (before minification) | 400 B |"));
    assert!(report.contains("| 300 B | 75.0% | `catalog.js` |"));
    assert!(report.contains("| 100 B | 25.0% | `main.js` |"));
    assert!(report.contains("| 200 B | `catalog.js` |"));
    assert!(report.contains("| 100 B | `catalog.js` |"));
    assert!(report.contains("**Rendered size**: 300 B"));
    assert!(report.contains("[RENDERED_BYTES: catalog.js = 300 bytes]"));

    let json = serde_json::to_value(&data).unwrap();
    assert_eq!(json["modules"][1]["size"], 500);
    assert!(json["modules"][1].get("renderedSize").is_none());
    assert!(json["chunks"][0].get("renderedModules").is_none());
  }

  #[test]
  fn zero_rendered_bytes_do_not_fall_back_to_source_size() {
    let data = AnalyzeData {
      meta: None,
      chunks: Vec::new(),
      modules: vec![ModuleData {
        id: "mod-0".into(),
        path: "catalog.js".into(),
        source_size: 500,
        rendered_size: 0,
        importers: None,
      }],
    };
    assert!(render_markdown(&data).contains("| 0 B | 0.0% | `catalog.js` |"));
  }
}
