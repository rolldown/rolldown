//! CommonJS hoisting: lowers a CommonJS module into plain top-level bindings, with no wrapper and
//! no exports object. See internal-docs/commonjs-hoisting/implementation.md.

use oxc::span::SPAN;
use rolldown_common::{
  EcmaViewMeta, ExportsKind, ImportKind, ImportRecordMeta, LocalExport,
  MemberExprObjectReferencedType, Module, ModuleIdx, Specifier, SymbolOrMemberExprRef,
  TaggedSymbolRef,
};
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::types::linking_metadata::HoistedCommonjs;

use super::LinkStage;

impl LinkStage<'_> {
  /// Finds the modules that may skip the default CommonJS wrapper. A candidate passes conditions
  /// 1 to 3 of the predicate: the scanner accepted its body (`commonjs_hoist_info`), it is not an
  /// entry, and only static imports reach it, each in a way that plain bindings can serve.
  /// `determine_module_exports_kind` and `wrap_modules` do not add the default wrapper to a
  /// candidate, but every override and `wrap_module_recursively` still can. That keeps
  /// condition 4.
  ///
  /// `SafelyTreeshakeCommonjs` is not a condition: any `module` reference and any read of
  /// `exports.<name>` clear it, but a binding models both `module.exports.<name> = ...` and a
  /// static read.
  pub(super) fn compute_commonjs_hoisting_candidates(&mut self) {
    if !self.options.experimental.is_commonjs_hoisting_enabled() {
      return;
    }
    let mut candidates = self
      .module_table
      .modules
      .iter()
      .filter_map(Module::as_normal)
      .filter(|module| {
        module.commonjs_hoist_info.is_some() && !self.entries.contains_key(&module.idx)
      })
      .map(|module| module.idx)
      .collect::<FxIndexSet<_>>();
    if candidates.is_empty() {
      return;
    }

    let hoist_info = |module_idx: ModuleIdx| {
      self.module_table[module_idx]
        .as_normal()
        .and_then(|module| module.commonjs_hoist_info.as_deref())
    };
    let is_export_of = |module_idx: ModuleIdx, name: &str| {
      hoist_info(module_idx)
        .is_some_and(|info| info.exports.iter().any(|(export, _)| export == name))
    };
    let may_read_this = |module_idx: ModuleIdx, name: &str| {
      hoist_info(module_idx).is_some_and(|info| info.may_read_this.contains(name))
    };
    let mut rejected = vec![];
    for importer in self.module_table.modules.iter().filter_map(Module::as_normal) {
      // `require()` and `import()` can leave the body unevaluated, and `export *` copies the keys
      // of the exports object at run time. A direct `eval` can read any import as a value.
      for rec in &importer.import_records {
        if let Some(importee) = rec.resolved_module
          && candidates.contains(&importee)
          && (rec.kind != ImportKind::Import
            || rec.is_defer_phase()
            || rec.meta.contains(ImportRecordMeta::IsExportStar)
            || importer.meta.has_eval())
        {
          rejected.push(importee);
        }
      }

      let importee_of = |symbol_ref| {
        let named_import = importer.named_imports.get(symbol_ref)?;
        let importee = importer.import_records[named_import.record_idx].resolved_module?;
        candidates.contains(&importee).then_some((named_import, importee))
      };
      for named_import in importer.named_imports.values() {
        let Some(importee) = importer.import_records[named_import.record_idx].resolved_module
        else {
          continue;
        };
        // A missing name reads `undefined` from the exports object, but it is an error for a
        // binding.
        if candidates.contains(&importee)
          && matches!(
            &named_import.imported,
            Specifier::Literal(name) if name != "default" && !is_export_of(importee, name)
          )
        {
          rejected.push(importee);
        }
      }

      // An importer of the re-exporter can use the default export or the namespace as a value, and
      // it can call a re-exported function as a method of its own namespace. This pass cannot see
      // that importer.
      for local_export in importer.named_exports.values() {
        if let Some((named_import, importee)) = importee_of(&local_export.referenced)
          && match &named_import.imported {
            Specifier::Star => true,
            Specifier::Literal(name) => name == "default" || may_read_this(importee, name),
          }
        {
          rejected.push(importee);
        }
      }

      // A hoisted module has no exports object and no namespace object, so each use of the
      // default import or the namespace must be a static read or call of an export.
      for stmt_info in self.stmt_infos[importer.idx].iter() {
        for referenced in &stmt_info.referenced_symbols {
          match referenced {
            // `m` or `ns` as a value, for example `send(m)`, `Object.keys(ns)` or `m[key]`.
            SymbolOrMemberExprRef::Symbol(symbol_ref) => {
              if let Some((named_import, importee)) = importee_of(symbol_ref)
                && is_default_or_namespace(&named_import.imported)
              {
                rejected.push(importee);
              }
            }
            SymbolOrMemberExprRef::MemberExpr(member_expr) => {
              if matches!(member_expr.object_ref_type, MemberExprObjectReferencedType::Named) {
                continue;
              }
              let Some((_, importee)) = importee_of(&member_expr.object_ref) else { continue };
              let Some(prop) = member_expr.prop_and_span_list.first() else {
                // A namespace membership check (`key in ns`) observes the exports object.
                rejected.push(importee);
                continue;
              };
              // - `m.a = 1` and `delete ns.a` write the object.
              // - `m.default`, `ns.default` and a name that the module never writes read the
              //   object.
              // - `m.f()` and `ns.f()` pass the object as `this`.
              let is_rejected = member_expr.is_write
                || !is_export_of(importee, &prop.name)
                || (member_expr.is_callee
                  && member_expr.prop_and_span_list.len() == 1
                  && may_read_this(importee, &prop.name));
              if is_rejected {
                rejected.push(importee);
              }
            }
          }
        }
      }
    }
    for module_idx in rejected {
      candidates.swap_remove(&module_idx);
    }
    self.commonjs_hoisting_candidates = candidates;
  }

  /// Hoists each candidate that no wrapper reached: the module becomes an ESM module for every
  /// later pass. Each export binds to the facade of its first write, and every write declares
  /// that binding. The `default` export lets `import m` resolve, and `m.<name>` resolves to the
  /// binding (`bind_imports_and_exports`). No statement declares the default export or reads the
  /// namespace, because `compute_commonjs_hoisting_candidates` rejects each other use of them.
  pub(super) fn hoist_commonjs_modules(&mut self) {
    let candidates = std::mem::take(&mut self.commonjs_hoisting_candidates);
    for module_idx in candidates {
      if !self.metas[module_idx].wrap_kind().is_none() {
        continue;
      }
      let Some(module) = self.module_table[module_idx].as_normal_mut() else { continue };
      let Some(info) = module.commonjs_hoist_info.take() else { continue };
      let stmt_infos = &mut self.stmt_infos[module_idx];

      let mut exports = FxIndexMap::default();
      let mut named_exports = FxHashMap::default();
      let read_names = info.reads.iter().map(|(_, name)| name.clone()).collect::<FxHashSet<_>>();
      for (name, facades) in info.exports {
        let binding = facades[0].referenced;
        let mut declaring_stmts = FxIndexSet::default();
        for facade in &facades {
          self.symbols.link(facade.referenced, binding);
          declaring_stmts.extend(stmt_infos.declared_stmts_by_symbol(&facade.referenced));
        }
        for stmt_idx in declaring_stmts {
          stmt_infos.declare_symbol_for_stmt(stmt_idx, TaggedSymbolRef::normal(binding));
        }
        // The scanner keeps a constant only for one write that always runs. So, like an ESM
        // constant, the constant needs no declaration when every read inlines it. A read in the
        // module can run before the write, so it reads the binding, which must stay declared.
        if !read_names.contains(&name)
          && let Some(constant) = self.global_constant_symbol_map.get_mut(&binding)
        {
          constant.commonjs_export = false;
        }
        named_exports.insert(
          name.clone(),
          LocalExport { span: facades[0].span, referenced: binding, came_from_commonjs: false },
        );
        exports.insert(name, binding);
      }
      for (stmt_idx, name) in info.reads {
        stmt_infos[stmt_idx].referenced_symbols.push(exports[&name].into());
      }

      named_exports.insert(
        "default".into(),
        LocalExport {
          span: SPAN,
          referenced: module.default_export_ref,
          came_from_commonjs: false,
        },
      );

      module.named_exports = named_exports;
      module.exports_kind = ExportsKind::Esm;
      // An export write that nothing reads is a dead declaration now, so tree shaking may remove
      // it like in a module that only writes static exports.
      module.meta.insert(EcmaViewMeta::SafelyTreeshakeCommonjs);
      self.metas[module_idx].hoisted_commonjs = Some(Box::new(HoistedCommonjs { exports }));
      self.safely_merge_cjs_ns_map.remove(&module_idx);
    }
  }
}

fn is_default_or_namespace(imported: &Specifier) -> bool {
  match imported {
    Specifier::Star => true,
    Specifier::Literal(name) => name == "default",
  }
}
