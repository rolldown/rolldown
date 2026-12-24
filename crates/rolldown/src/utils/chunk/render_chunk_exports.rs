use std::borrow::Cow;
use std::fmt::Write as _;

use oxc_str::CompactStr;
use rolldown_common::{
  Chunk, ChunkKind, ExportsKind, ExternalModule, GetLocalDb, ImportRecordMeta, IndexModules,
  ModuleIdx, NamespaceAlias, NormalizedBundlerOptions, OutputExports, OutputFormat, Platform,
  SymbolRef, SymbolRefDb, SymbolRefFlags, WrapKind,
};
use rolldown_utils::{
  concat_string,
  ecmascript::{
    escape_non_ascii, property_access_str_with_ascii, to_ecma_string_literal,
    to_module_import_export_name_with_ascii,
  },
  indexmap::FxIndexSet,
};
use rustc_hash::FxHashSet;

use crate::ast_scanner::const_eval::eval_can_assign;
use crate::esm_init_obligations::{WrappedEsmInitTarget, collect_entry_reexported_wrapper_inits};
use crate::{stages::link_stage::LinkStageOutput, types::generator::GenerateContext};

pub fn render_wrapped_entry_chunk(
  ctx: &GenerateContext<'_>,
  export_mode: Option<&OutputExports>,
) -> Option<String> {
  if let ChunkKind::EntryPoint { module: entry_id, .. } = ctx.chunk.kind {
    let entry_meta = &ctx.link_output.metas[entry_id];
    // A module of a deferred closure evaluates on request, not when its chunk loads.
    if ctx.chunk_graph.lazy_dynamic_defer_host(entry_id, entry_meta) == Some(ctx.chunk_idx) {
      return None;
    }
    if matches!(entry_meta.wrap_kind(), WrapKind::Cjs) {
      if matches!(ctx.options.format, OutputFormat::Cjs)
        && let Some(host_idx) = ctx.chunk_graph.module_to_chunk[entry_id]
        && host_idx != ctx.chunk_idx
        && ctx.chunk_graph.chunk_table[host_idx].entry_module_idx() == Some(entry_id)
      {
        let require_binding = &ctx.chunk.require_binding_names_for_other_chunks[&host_idx];
        return Some(concat_string!("module.exports = ", require_binding, ";\n"));
      }
      let wrapper_ref = entry_meta.wrapper_ref.as_ref().unwrap();

      let wrapper_ref_name = ctx.finalized_string_pattern_for_symbol_ref(
        *wrapper_ref,
        ctx.chunk_idx,
        &ctx.chunk.canonical_names,
      );
      let wrapper_ref_name = escape_non_ascii(&wrapper_ref_name, ctx.options.charset.is_ascii());

      return match ctx.options.format {
        OutputFormat::Esm => {
          // export default require_xxx();
          Some(concat_string!("export default ", wrapper_ref_name.as_ref(), "();\n"))
        }
        OutputFormat::Cjs => {
          if matches!(&export_mode, Some(OutputExports::Named)) {
            Some(render_object_define_property(
              "default",
              &concat_string!(wrapper_ref_name, "()"),
              ctx.options.charset.is_ascii(),
              ctx.options.format,
            ))
          } else {
            // module.exports = require_xxx();
            Some(concat_string!("module.exports = ", wrapper_ref_name, "();\n"))
          }
        }
        OutputFormat::Iife | OutputFormat::Umd => {
          if matches!(&export_mode, Some(OutputExports::Named)) {
            Some(render_object_define_property(
              "default",
              &concat_string!(wrapper_ref_name, "()"),
              ctx.options.charset.is_ascii(),
              ctx.options.format,
            ))
          } else {
            // return require_xxx();
            Some(concat_string!("return ", wrapper_ref_name, "();\n"))
          }
        }
      };
    }

    if let Some(targets) = ctx.order_wrap_state.consumer_local_namespace_targets(entry_id) {
      let mut rendered = String::new();
      for target in targets {
        let wrapper_ref = match target {
          WrappedEsmInitTarget::Module(module_idx) => {
            let target =
              ctx.esm_init_target(*module_idx).expect("entry init target should have a wrapper");
            debug_assert!(!target.tla_tainted);
            target.wrapper_ref
          }
          WrappedEsmInitTarget::CjsCarrier(key) => {
            ctx
              .order_wrap_state
              .order_cjs_carrier(*key)
              .expect("entry CJS carrier should exist")
              .wrapper_ref
          }
          WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
            let meta = &ctx.link_output.metas[*module_idx];
            debug_assert!(!meta.is_tla_or_contains_tla_dependency);
            meta
              .shared_deferred_eager_init
              .as_ref()
              .expect("shared deferred eager init target should have metadata")
              .symbol
          }
        };
        let wrapper_name = ctx.finalized_string_pattern_for_symbol_ref(
          wrapper_ref,
          ctx.chunk_idx,
          &ctx.chunk.canonical_names,
        );
        let wrapper_name = escape_non_ascii(&wrapper_name, ctx.options.charset.is_ascii());
        writeln!(rendered, "{wrapper_name}();").expect("writing to a string cannot fail");
      }
      return Some(rendered);
    }

    let reexport_init_calls = render_entry_reexported_wrapper_init_calls(ctx, entry_id, entry_meta);

    match ctx.esm_init_target(entry_id) {
      Some(target) => {
        let wrapper_ref_name = ctx.finalized_string_pattern_for_symbol_ref(
          target.wrapper_ref,
          ctx.chunk_idx,
          &ctx.chunk.canonical_names,
        );
        let wrapper_ref_name = escape_non_ascii(&wrapper_ref_name, ctx.options.charset.is_ascii());
        let own_init_call = if target.tla_tainted {
          concat_string!("await ", wrapper_ref_name, "();")
        } else {
          concat_string!(wrapper_ref_name, "();")
        };
        match reexport_init_calls {
          Some(mut calls) => {
            calls.push_str(&own_init_call);
            Some(calls)
          }
          None => Some(own_init_call),
        }
      }
      None => reexport_init_calls,
    }
  } else {
    None
  }
}

/// Off-strict, an unwrapped entry can re-export bindings owned by an ESM-wrapped module while
/// every statement that could call its `init_*` was tree-shaken. The re-export chain resolves
/// bindings symbol-to-symbol, but without an init call those bindings read as `undefined` at
/// runtime (issue #10543).
///
/// `register_entry_export_depended_symbols` imports the wrappers from the same collector used
/// here. An entry hosting its own body gets the calls as a body prelude from the finalizer
/// (`entry_reexported_wrapper_init_prelude`); this chunk-tail path serves facade chunks that host
/// no entry body. Wrapped entries initialize their re-export sources through their own wrapper
/// instead, preserving source order even when the sources are hosted in another chunk.
fn render_entry_reexported_wrapper_init_calls(
  ctx: &GenerateContext<'_>,
  entry_id: ModuleIdx,
  entry_meta: &crate::types::linking_metadata::LinkingMetadata,
) -> Option<String> {
  if ctx.options.is_strict_execution_order_enabled() {
    // Strict execution order routes entry initialization through order-wrap lowering
    // (consumer-local targets and entry facades) instead.
    return None;
  }
  if ctx.chunk_graph.module_to_chunk[entry_id] == Some(ctx.chunk_idx) {
    return None;
  }
  let inits = collect_entry_reexported_wrapper_inits(
    entry_id,
    entry_meta,
    &ctx.link_output.metas,
    &ctx.link_output.module_table.modules,
    &ctx.link_output.symbol_db,
    Some(&ctx.chunk.canonical_names),
  );
  let mut rendered = String::new();
  for init in inits {
    let wrapper_name = ctx.finalized_string_pattern_for_symbol_ref(
      init.wrapper_ref,
      ctx.chunk_idx,
      &ctx.chunk.canonical_names,
    );
    let wrapper_name = escape_non_ascii(&wrapper_name, ctx.options.charset.is_ascii());
    if init.tla_tainted {
      // Defensive parity with `wrapped_esm_init_call_expr`'s `await_if_tla`; believed
      // unreachable today. Non-`esm` formats reject top-level await at scan time
      // (`AstScanner::handle_top_level_await`), so this cannot produce an `await` inside a
      // plain iife/umd/cjs factory. Under `esm`, every off-strict `WrapKind::Esm` cause is
      // blocked from combining with TLA: a `require` reaching a TLA subtree is a build error
      // (`REQUIRE_TLA`), and the dynamic-import-with-splitting-disabled cause is single-chunk,
      // where a statement-position or metadata init always covers the module first.
      writeln!(rendered, "await {wrapper_name}();").expect("writing to a string cannot fail");
    } else {
      writeln!(rendered, "{wrapper_name}();").expect("writing to a string cannot fail");
    }
  }
  (!rendered.is_empty()).then_some(rendered)
}

fn external_star_reexport_source<'a>(
  ctx: &'a GenerateContext<'_>,
  alias: &NamespaceAlias,
  exported_name: &CompactStr,
) -> Option<&'a ExternalModule> {
  let link = ctx.link_output;
  let barrel = link.module_table[alias.namespace_ref.owner].as_normal()?;
  let entry = link.module_table[ctx.chunk.entry_module_idx()?].as_normal()?;
  let import = entry.named_imports.get(&entry.named_exports.get(exported_name)?.referenced)?;
  let meta = &link.metas[barrel.idx];
  if entry.import_records[import.record_idx].resolved_module != Some(barrel.idx)
    || alias.namespace_ref != barrel.namespace_object_ref
    || !meta.wrap_kind().is_none()
    || meta.resolved_exports.contains_key(&alias.property_name)
    || ctx.chunk_graph.module_to_chunk[barrel.idx] != Some(ctx.chunk_idx)
  {
    return None;
  }
  // Count internal and unresolved stars as well as resolved external ones.
  let mut records =
    barrel.import_records.iter().filter(|rec| rec.meta.contains(ImportRecordMeta::IsExportStar));
  let record = records.next()?;
  link.module_table[record.resolved_module?].as_external().filter(|_| {
    records.next().is_none()
      && meta.ns_star_external_re_export_emitted(record.meta, OutputFormat::Esm)
  })
}

#[expect(clippy::too_many_lines)] // Dispatches over every output format and export mode inline.
pub fn render_chunk_exports(
  ctx: &GenerateContext<'_>,
  export_mode: Option<&OutputExports>,
) -> Option<String> {
  let GenerateContext { chunk, link_output, options, .. } = ctx;
  let ascii_only = options.charset.is_ascii();
  let mut export_items: Vec<(CompactStr, SymbolRef)> = ctx.render_export_items_index_vec
    [ctx.chunk_idx]
    .iter()
    .flat_map(|(symbol_ref, names)| {
      let symbol_ref = *symbol_ref;
      names.iter().map(move |name| (name.clone(), symbol_ref))
    })
    .collect();

  match options.format {
    OutputFormat::Esm => {
      // If this is an entry point with a CJS wrapper, render_wrapped_entry_chunk already handles
      // the default export, so we should filter it out from export_items to avoid duplicates.
      if let ChunkKind::EntryPoint { module: entry_id, .. } = chunk.kind {
        let entry_meta = &link_output.metas[entry_id];
        if matches!(entry_meta.wrap_kind(), WrapKind::Cjs) {
          export_items.retain(|(exported_name, _)| exported_name.as_str() != "default");
        }
      }

      if export_items.is_empty() && !matches!(ctx.options.platform, Platform::Node) {
        return None;
      }
      let graph = ctx.chunk_graph;
      let forward_stars = graph.chunk_table.len()
        == graph.post_chunk_optimization_operations.len() + 1
        && chunk.entry_module_idx().is_some_and(|id| link_output.metas[id].wrap_kind().is_none())
        && !ctx.order_wrap_state.has_order_wrappers();
      let mut forward_chunk = None;
      let mut s = String::new();
      let rendered_items = export_items
        .into_iter()
        .filter_map(|(exported_name, export_ref)| {
          let canonical_ref = link_output.symbol_db.canonical_ref_for(export_ref);
          let symbol = link_output.symbol_db.get(canonical_ref);
          // An ESM export needs a binding of this file; a symbol an inline common chunk record
          // owns is reachable only through a bridge, so selection keeps such a record a file.
          assert!(
            symbol
              .chunk_idx
              .is_none_or(|owner| owner == ctx.chunk_idx || !ctx.inline_state.is_record(owner)),
            "chunk {:?} exports `{}`, a symbol of inline common chunk record {:?}",
            ctx.chunk_idx,
            exported_name,
            symbol.chunk_idx
          );
          let canonical_name = link_output
            .symbol_db
            .canonical_name_for_or_original(canonical_ref, &chunk.canonical_names);
          let rendered_canonical_name = escape_non_ascii(canonical_name, ascii_only);
          // The finalizer declares the exports synthesized for a CommonJS star export.
          let declared_by_finalizer = || {
            let owner = link_output.module_table[canonical_ref.owner].as_normal().unwrap();
            owner.named_imports.get(&canonical_ref).is_some_and(|import| {
              let record = &owner.import_records[import.record_idx];
              record.meta.contains(ImportRecordMeta::CjsStarNamedExports)
            })
          };
          if let Some(ns_alias) = &symbol.namespace_alias
            && !declared_by_finalizer()
          {
            if forward_stars
              && let Some(external) = external_star_reexport_source(ctx, ns_alias, &exported_name)
              && *forward_chunk.get_or_insert_with(|| {
                !chunk.modules.iter().any(|&id| link_output.module_table[id].as_normal().unwrap().meta.has_eval())
                  && !chunk.exports_to_other_chunks.keys().any(|&reference| {
                    let db = &link_output.symbol_db;
                    let symbol = db.get(db.canonical_ref_for(reference));
                    matches!(&symbol.namespace_alias, Some(alias) if alias.property_name == "default")
                  })
              })
            {
              let imported = &ns_alias.property_name;
              let mut spec = to_module_import_export_name_with_ascii(imported, ascii_only);
              if imported != &exported_name {
                let name = to_module_import_export_name_with_ascii(&exported_name, ascii_only);
                write!(spec, " as {name}").unwrap();
              }
              let path = external.get_import_path(chunk, ctx.resolved_paths);
              let path = to_ecma_string_literal(&path, ascii_only);
              write!(s, "export {{ {spec} }} from {path}").unwrap();
              if let Some(attributes) = external.attributes.to_with_clause(ascii_only) {
                write!(s, " {attributes}").unwrap();
              }
              s.push_str(";\n");
              return None;
            }
            let canonical_ns_name = link_output
              .symbol_db
              .canonical_name_for_or_original(ns_alias.namespace_ref, &chunk.canonical_names);
            let property_name = &ns_alias.property_name;
            s.push_str("var ");
            s.push_str(&rendered_canonical_name);
            s.push_str(" = ");
            s.push_str(&property_access_str_with_ascii(
              &escape_non_ascii(canonical_ns_name, ascii_only),
              property_name,
              ascii_only,
            ));
            s.push_str(";\n");
          }

          Some(if canonical_name == exported_name {
            rendered_canonical_name
          } else {
            Cow::Owned(concat_string!(
              rendered_canonical_name,
              " as ",
              to_module_import_export_name_with_ascii(&exported_name, ascii_only)
            ))
          })
        })
        .collect::<Vec<_>>();
      if rendered_items.is_empty() && !s.is_empty() {
        return Some(s);
      }
      s.push_str("export { ");
      for (i, item) in rendered_items.iter().enumerate() {
        if i > 0 {
          s.push_str(", ");
        }
        s.push_str(item);
      }
      s.push_str(" };");
      Some(s)
    }
    OutputFormat::Cjs | OutputFormat::Iife | OutputFormat::Umd => {
      let mut s = String::new();
      match chunk.kind {
        ChunkKind::EntryPoint { module, .. } => {
          let module =
            &link_output.module_table[module].as_normal().expect("should be normal module");
          if !matches!(module.exports_kind, ExportsKind::Esm) {
            export_items.retain(|(_, export_ref)| {
              let canonical_ref = link_output.symbol_db.canonical_ref_for(*export_ref);
              canonical_ref.owner != module.idx
            });
          }
          let wrapper_exports_default = matches!(options.format, OutputFormat::Cjs)
            && matches!(export_mode, Some(OutputExports::Default))
            && matches!(link_output.metas[module.idx].wrap_kind(), WrapKind::Cjs);
          // A lazy host loads without running its module: `init_x()` assigns the bindings
          // later. A value copy at load keeps `undefined`, also for a `const`, so each export is
          // a getter, as in a common chunk. The mode stays `Named`, because other chunks import
          // `init_x`, which is not a declared export (`export_mode_module`).
          // See internal-docs/import-defer/implementation.md.
          let is_lazy_defer_host =
            ctx.chunk_graph.lazy_dynamic_defer_host(module.idx, &link_output.metas[module.idx])
              == Some(ctx.chunk_idx);
          if !wrapper_exports_default && !export_items.is_empty() {
            let rendered_items = export_items
              .into_iter()
              .map(|(exported_name, export_ref)| {
                let canonical_ref = link_output.symbol_db.canonical_ref_for(export_ref);
                let exported_value = ctx.finalized_string_pattern_for_symbol_ref(
                  canonical_ref,
                  ctx.chunk_idx,
                  &chunk.canonical_names,
                );
                let exported_value = escape_non_ascii(&exported_value, ascii_only);

                match export_mode {
                  Some(OutputExports::Named) => {
                    // A strict-execution-order wrapper (`init_*`) self-rebinds on first call
                    // (`function init_x() { return (init_x = __esmMin(cb))() }`), so any
                    // cross-chunk export of it must expose a *live* getter. A value snapshot
                    // (`exports.init_x = init_x`) would freeze the pre-rebind function and re-run
                    // the module body on every later call. On current inputs wrapper refs only
                    // render through the common-chunk arm below (an entry chunk holding an
                    // order-wrapped module is split into a facade), which is unconditionally a
                    // getter; this entry-chunk pin is defense-in-depth so no future topology or
                    // optimization can route a wrapper into the value-snapshot branch.
                    let is_order_wrapper_ref =
                      ctx.order_wrap_state.is_execution_order_wrapper_ref(canonical_ref);
                    let keep_live_binding = must_keep_live_binding(
                      export_ref,
                      &link_output.symbol_db,
                      options,
                      &link_output.module_table.modules,
                    );
                    // Today `must_keep_live_binding` keeps wrapper refs live on its own, but only
                    // because the facade ref happens to lack `IsNotReassigned` — an emergent
                    // property, not a guaranteed one. If it ever breaks (e.g. a single-assignment
                    // optimization starts flagging facades), fail loudly in debug builds instead
                    // of silently leaning on the explicit `is_order_wrapper_ref` disjunct below.
                    debug_assert!(
                      !is_order_wrapper_ref || keep_live_binding,
                      "a strict-execution-order wrapper ref must never take the value-snapshot \
                       export branch (`exports.{exported_name} = {exported_value}`): it would \
                       freeze the pre-rebind function and re-run the module body",
                    );
                    if is_order_wrapper_ref || keep_live_binding || is_lazy_defer_host {
                      render_object_define_property(
                        &exported_name,
                        &exported_value,
                        ascii_only,
                        options.format,
                      )
                    } else if exported_name.as_str() == "__proto__" {
                      // `__proto__` has special semantics - assigning to it sets the prototype
                      // instead of creating a property. We must use Object.defineProperty to
                      // set an actual property named "__proto__".
                      render_object_define_property_value(
                        &exported_name,
                        &exported_value,
                        ascii_only,
                      )
                    } else {
                      concat_string!(
                        property_access_str_with_ascii(
                          "exports",
                          exported_name.as_str(),
                          ascii_only
                        ),
                        " = ",
                        exported_value.as_ref(),
                        ";"
                      )
                    }
                  }
                  Some(OutputExports::Default) => {
                    if matches!(options.format, OutputFormat::Cjs) {
                      concat_string!("module.exports = ", exported_value.as_ref(), ";")
                    } else {
                      concat_string!("return ", exported_value.as_ref(), ";")
                    }
                  }
                  Some(OutputExports::None) => String::new(),
                  _ => unreachable!(),
                }
              })
              .collect::<Vec<_>>();
            s.push_str(&rendered_items.join("\n"));
          }

          let meta = &ctx.link_output.metas[module.idx];
          let external_modules = meta
            .star_exports_from_external_modules
            .iter()
            .filter_map(|rec_idx| module.ecma_view.import_records[*rec_idx].resolved_module)
            .chain(ctx.chunk.entry_level_external_module_idx.iter().copied())
            .collect::<FxIndexSet<ModuleIdx>>();

          // Track already imported external modules to avoid duplicates
          // First check if any of these external modules have already been imported elsewhere in the chunk
          let mut imported_external_modules: FxHashSet<SymbolRef> = ctx
            .chunk
            .direct_imports_from_external_modules
            .iter()
            .map(|(idx, _)| {
              let external = &ctx.link_output.module_table[*idx]
                .as_external()
                .expect("Should be external module here");
              external.namespace_ref
            })
            .chain(ctx.chunk.import_symbol_from_external_modules.iter().map(|idx| {
              let external = &ctx.link_output.module_table[*idx]
                .as_external()
                .expect("Should be external module here");
              external.namespace_ref
            }))
            .chain(
              matches!(options.format, OutputFormat::Cjs)
                .then(|| {
                  ctx
                    .chunk_graph
                    .hoisted_entry_external_imports
                    .iter()
                    .filter(|&&(chunk_idx, _)| chunk_idx == ctx.chunk_idx)
                    .map(|&(_, idx)| {
                      ctx.link_output.module_table[idx]
                        .as_external()
                        .expect("Should be external module here")
                        .namespace_ref
                    })
                })
                .into_iter()
                .flatten(),
            )
            .collect();
          external_modules.iter().for_each(|idx| {
          let external = &ctx.link_output.module_table[*idx].as_external().expect("Should be external module here");
          let canonical_ref = ctx.link_output.symbol_db.canonical_ref_for(external.namespace_ref);
          let binding_ref_name = ctx.chunk.raw_external_ns_names.get(&canonical_ref).map_or_else(
            || {
              ctx
                .link_output
                .symbol_db
                .canonical_name_for_or_original(external.namespace_ref, &ctx.chunk.canonical_names)
            },
            CompactStr::as_str,
          );
          let binding_ref_name = escape_non_ascii(binding_ref_name, ascii_only);
          // The CommonJS lexer recognizes this re-export pattern with function syntax.
          let (for_each, getter_start, getter_end) = if matches!(options.format, OutputFormat::Cjs | OutputFormat::Umd) {
            (").forEach(function (k) {\n", "function () { return ", "; }\n")
          } else {
            (").forEach((k) => {\n", "() => ", ",\n")
          };
          let import_stmt = if ctx.options.external_live_bindings {
            concat_string!(
              "Object.keys(",binding_ref_name, for_each,
              "  if (k !== 'default' && !Object.prototype.hasOwnProperty.call(exports, k)) Object.defineProperty(exports, k, {\n",
              "    enumerable: true,\n",
              "    get: ",getter_start,binding_ref_name,"[k]",getter_end,
              "  });\n",
              "});\n"
            )
          } else {
            // Assigning `exports['__proto__']` would replace the prototype instead of adding an export.
            concat_string!(
              "Object.prototype.hasOwnProperty.call(",binding_ref_name, ", '__proto__') &&\n",
              "  !Object.prototype.hasOwnProperty.call(exports, '__proto__') &&\n",
              "  Object.defineProperty(exports, '__proto__', { enumerable: true, value: ",binding_ref_name,"['__proto__'] });\n",
              "Object.keys(",binding_ref_name, for_each,
              "  if (k !== 'default' && !Object.prototype.hasOwnProperty.call(exports, k)) exports[k] = ",binding_ref_name,"[k];\n",
              "});\n"
            )
          };

          s.push('\n');
          // Only generate require statement if this external module hasn't been imported yet
          if imported_external_modules.insert(external.namespace_ref) {
            let import_path = to_ecma_string_literal(
              &external.get_import_path(chunk, ctx.resolved_paths),
              ascii_only,
            );
            writeln!(s, "var {binding_ref_name} = require({import_path});").unwrap();
          }
          s.push_str(&import_stmt);
        });
        }
        ChunkKind::Common => {
          let rendered_items = export_items
            .into_iter()
            .map(|(exported_name, export_ref)| {
              let exported_value = ctx.finalized_string_pattern_for_symbol_ref(
                export_ref,
                ctx.chunk_idx,
                &chunk.canonical_names,
              );
              render_object_define_property(
                &exported_name,
                &escape_non_ascii(&exported_value, ascii_only),
                ascii_only,
                options.format,
              )
            })
            .collect::<Vec<_>>();
          s.push_str(&rendered_items.join("\n"));
        }
      }

      if s.is_empty() {
        return None;
      }
      Some(s)
    }
  }
}

#[inline]
pub fn render_object_define_property(
  key: &str,
  value: &str,
  ascii_only: bool,
  format: OutputFormat,
) -> String {
  let key = to_ecma_string_literal(key, ascii_only);
  // Keep the function-expression getter syntax supported by Node's CommonJS lexer.
  let (getter_start, getter_end) = if matches!(format, OutputFormat::Cjs | OutputFormat::Umd) {
    ("function () {\n    return ", ";\n  }")
  } else {
    ("() => ", "")
  };
  concat_string!(
    "Object.defineProperty(exports, ",
    key,
    ", {
  enumerable: true,
  get: ",
    getter_start,
    value,
    getter_end,
    "
});"
  )
}

#[inline]
pub fn render_object_define_property_value(key: &str, value: &str, ascii_only: bool) -> String {
  let key = to_ecma_string_literal(key, ascii_only);
  concat_string!(
    "Object.defineProperty(exports, ",
    key,
    ", {
  enumerable: true,
  value: ",
    value,
    "
});"
  )
}

pub fn get_export_items(chunk: &Chunk) -> Vec<(CompactStr, SymbolRef)> {
  let mut export_items = chunk
    .exports_to_other_chunks
    .iter()
    .flat_map(|(export_ref, alias_list)| {
      alias_list.iter().map(|alias| (alias.clone(), *export_ref))
    })
    .collect::<Vec<_>>();

  export_items.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));

  export_items
}

pub fn get_chunk_export_names(chunk: &Chunk, graph: &LinkStageOutput) -> Vec<CompactStr> {
  if let ChunkKind::EntryPoint { module: entry_id, .. } = &chunk.kind {
    let entry_meta = &graph.metas[*entry_id];
    if matches!(entry_meta.wrap_kind(), WrapKind::Cjs) {
      return vec![CompactStr::new("default")];
    }
  }

  get_export_items(chunk).into_iter().map(|(exported_name, _)| exported_name).collect::<Vec<_>>()
}

pub fn get_chunk_export_names_with_ctx(ctx: &GenerateContext<'_>) -> Vec<CompactStr> {
  let GenerateContext { chunk, link_output, render_export_items_index_vec, .. } = ctx;
  if let ChunkKind::EntryPoint { module: entry_id, .. } = &chunk.kind {
    let entry_meta = &link_output.metas[*entry_id];
    if matches!(entry_meta.wrap_kind(), WrapKind::Cjs) {
      return vec![CompactStr::new("default")];
    }
  }
  render_export_items_index_vec[ctx.chunk_idx].values().flatten().cloned().collect::<Vec<_>>()
}

fn must_keep_live_binding(
  export_ref: SymbolRef,
  symbol_db: &SymbolRefDb,
  options: &NormalizedBundlerOptions,
  modules: &IndexModules,
) -> bool {
  let canonical_ref = symbol_db.canonical_ref_for(export_ref);

  // Local write analysis cannot prove an external export is immutable.
  if canonical_ref.is_created_by_import_stmt_that_target_external(symbol_db, modules) {
    return options.external_live_bindings;
  }

  if canonical_ref.is_declared_by_const(symbol_db) {
    return false;
  }

  // Unlike `is_not_reassigned`, this ignores `ReadBeforeAssigned`: a read before the declaration
  // assigns the binding does not change the value the export ends up with. `IsNotReassigned` does
  // not see an assignment inside direct `eval`. For unknown case, we consider it as reassigned.
  if canonical_ref
    .flags(symbol_db)
    .is_some_and(|flags| flags.contains(SymbolRefFlags::IsNotReassigned))
    && !eval_can_assign(symbol_db.local_db(canonical_ref.owner).scoping(), canonical_ref.symbol)
  {
    return false;
  }

  true
}
