use std::sync::Arc;

use indexmap::map::Entry;
use oxc::allocator::GetAllocator;
use oxc::ast::builder::AstBuilder;
use oxc::{
  allocator::{ReplaceWith, TakeIn},
  ast::ast::{self, Expression, Statement},
  semantic::{SemanticBuilder, Stats},
  span::SPAN,
};
use oxc_str::CompactStr;
use rolldown_common::{
  EcmaModuleAstUsage, ExportsKind, GetLocalDbMut, JSON_WRAPPER_BYTES, LocalExport, Module,
  ModuleIdx, ModuleType, NormalModule, StmtInfo, StmtInfoIdx, StmtInfos, SymbolOrMemberExprRef,
  SymbolRef, SymbolRefDbForModule, TaggedSymbolRef, WrapKind,
};
use rolldown_ecmascript::EcmaAst;
use rolldown_ecmascript_utils::{ExpressionFactoryExt as _, StatementFactoryExt as _};
use rolldown_utils::ecmascript::legitimize_json_local_binding_name;
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::{
  indexmap::FxIndexMap,
  rayon::{IntoParallelRefMutIterator, ParallelIterator},
};
use rustc_hash::{FxBuildHasher, FxHashMap};
use smallvec::smallvec;

use super::LinkStage;
use crate::{ast_scanner::facade_symbol_reserve, type_alias::make_ecma_ast_unique};

/// Index of the first statement after the namespace statement (index 0).
const FIRST_TOP_LEVEL_STMT_IDX: StmtInfoIdx = StmtInfoIdx::from_raw_unchecked(1);

struct LazyModuleInfo {
  idx: ModuleIdx,
  exports_kind: ExportsKind,
  is_json: bool,
}

impl LinkStage<'_> {
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn generate_lazy_export(&mut self) {
    let lazy_modules = append_only_vec::AppendOnlyVec::new();
    self
      .module_table
      .modules
      .par_iter_mut()
      .zip(self.stmt_infos.par_iter_mut())
      .zip(self.ast_table.par_iter_mut())
      .filter_map(|((m, stmt_infos), ast)| m.as_normal_mut().map(|m| (m, stmt_infos, ast)))
      .filter(|(module, _, _)| module.meta.has_lazy_export())
      .for_each(|(module, stmt_infos, ast)| {
        let default_symbol_ref = module.default_export_ref;
        let is_json = matches!(module.module_type, ModuleType::Json);
        // The loop below edits every lazy AST. Do the copies for it here, in parallel.
        let ast = ast.as_mut().expect("a lazy module should have an AST");
        let export_bytes = if is_json && module.exports_kind != ExportsKind::CommonJs {
          json_exports_bytes(ast, module.is_default_only_json_module())
        } else {
          update_module_default_export_info(module, stmt_infos, default_symbol_ref);
          None
        };
        if let Some(export_bytes) = export_bytes
          && ast.arena_spare_bytes() < export_bytes
        {
          // Turning keys into exports can take more memory than the JSON itself. Copy even an
          // unshared AST then, because its arena would grow to three times its size.
          *ast = Arc::new(ast.clone_with_extra_capacity(export_bytes));
        } else {
          make_ecma_ast_unique(ast, export_bytes.unwrap_or(JSON_WRAPPER_BYTES));
        }
        lazy_modules.push(LazyModuleInfo {
          idx: module.idx,
          exports_kind: module.exports_kind,
          is_json,
        });

        // generate `module.exports = expr`
        if module.exports_kind == ExportsKind::CommonJs {
          // since the wrap arguments are generate on demand, we need to insert the module ref usage here.
          stmt_infos.infos[FIRST_TOP_LEVEL_STMT_IDX].eval_flags = true.into();
          module.ecma_view.ast_usage.insert(EcmaModuleAstUsage::ModuleRef);
        }
      });

    for LazyModuleInfo { idx: module_idx, exports_kind, is_json } in lazy_modules {
      if matches!(exports_kind, ExportsKind::CommonJs) {
        let ecma_ast = unique_lazy_ast(&mut self.ast_table[module_idx]);
        replace_first_expr_stmt(ecma_ast, LazyExportWrap::CjsExport);
        continue;
      }
      // ExportsKind == Esm && ModuleType == Json
      if is_json {
        // When `codeSplitting` is disabled, a default-only JSON module reached via `import()`
        // keeps its `WrapKind::Esm` wrapper so its payload allocates lazily on the first `import()`
        // call rather than eagerly at bundle startup.
        let keep_lazy_json_wrapper = self.options.code_splitting.is_disabled()
          && matches!(self.metas[module_idx].wrap_kind(), WrapKind::Esm)
          && self.module_table[module_idx].as_normal().is_some_and(|m| {
            m.is_default_only_json_module() && !m.dynamic_importers_idx.is_empty()
          });
        if !keep_lazy_json_wrapper {
          unwrap_json_module(self, module_idx);
          if json_object_expr_to_esm(self, module_idx) {
            continue;
          }
        }
        // if json is not a ObjectExpression (or keeps its lazy ESM wrapper), we will fallback to
        // normal esm lazy export transform
        let stmt_infos = &mut self.stmt_infos[module_idx];
        let module = &mut self.module_table[module_idx];
        let module = module.as_normal_mut().unwrap();
        let default_export_ref = module.default_export_ref;
        update_module_default_export_info(module, stmt_infos, default_export_ref);
      }

      let ecma_ast = unique_lazy_ast(&mut self.ast_table[module_idx]);
      replace_first_expr_stmt(ecma_ast, LazyExportWrap::EsmDefault);

      // Ensure exports_kind is set to Esm for all modules that generate ESM export syntax.
      // This is needed for proper CJS export rendering in preserveModules mode.
      let module = &mut self.module_table[module_idx];
      let module = module.as_normal_mut().unwrap();
      module.exports_kind = ExportsKind::Esm;
    }
  }
}

#[derive(Clone, Copy)]
enum LazyExportWrap {
  CjsExport,
  EsmDefault,
}

/// Estimates the arena bytes that turning a JSON module into exports allocates.
///
/// `json_object_to_exports` turns each top-level key into a `var` declaration, a reference, and an
/// export specifier. JSON with only a default export has no specifiers. Returns `None` for JSON that
/// is not an object, which only gets a wrapper.
fn json_exports_bytes(ecma_ast: &EcmaAst, is_default_only_json: bool) -> Option<usize> {
  let (node_bytes_per_key, copies_per_key) = if is_default_only_json { (240, 3) } else { (360, 5) };
  let guard = ecma_ast.lock_program();
  let Some(Statement::ExpressionStatement(stmt)) = guard.program().body.first() else {
    return None;
  };
  let Expression::ObjectExpression(object) = stmt.expression.without_parentheses() else {
    return None;
  };
  let mut bytes = JSON_WRAPPER_BYTES;
  for property in &object.properties {
    let ast::ObjectPropertyKind::ObjectProperty(property) = property else { continue };
    let key_len = match &property.key {
      ast::PropertyKey::StringLiteral(key) | ast::PropertyKey::StaticStringLiteral(key) => {
        key.value.len()
      }
      ast::PropertyKey::StaticIdentifier(key) => key.name.len(),
      _ => 0,
    };
    bytes += node_bytes_per_key + copies_per_key * key_len;
  }
  Some(bytes)
}

/// `generate_lazy_export` made the AST of each lazy module unique before the edits.
fn unique_lazy_ast(ast_slot: &mut Option<Arc<EcmaAst>>) -> &mut EcmaAst {
  ast_slot.as_mut().and_then(Arc::get_mut).expect("a lazy module should have a unique AST")
}

/// Takes the expression of the first statement (which must be an `ExpressionStatement`)
/// and replaces the statement with either `module.exports = expr` or `export default expr`.
fn replace_first_expr_stmt(ecma_ast: &mut EcmaAst, kind: LazyExportWrap) {
  // SAFETY: The wrapper reuses the original expression and allocates in its arena.
  unsafe { ecma_ast.program_cell_mut() }.with_mut(|fields| {
    let ast_builder = AstBuilder::from_program(fields.allocator, fields.program);
    let Some(stmt) = fields.program.body.first_mut() else { unreachable!() };
    stmt.replace_with(|old| {
      let ast::Statement::ExpressionStatement(expr_stmt) = old else { unreachable!() };
      let expr = expr_stmt.unbox().expression;
      match kind {
        LazyExportWrap::CjsExport => Statement::new_module_exports_stmt(expr, &ast_builder),
        LazyExportWrap::EsmDefault => Statement::new_export_default_stmt(expr, &ast_builder),
      }
    });
  });
}

/// Returns the owned expression with any wrapping `(...)` parentheses removed.
fn into_without_parentheses(mut expr: Expression<'_>) -> Expression<'_> {
  while let Expression::ParenthesizedExpression(paren_expr) = expr {
    expr = paren_expr.unbox().expression;
  }
  expr
}

fn update_module_default_export_info(
  module: &mut NormalModule,
  stmt_infos: &mut StmtInfos,
  default_symbol_ref: SymbolRef,
) {
  module.named_exports.insert(
    "default".into(),
    LocalExport { span: SPAN, referenced: default_symbol_ref, came_from_commonjs: false },
  );
  stmt_infos
    .declare_symbol_for_stmt(FIRST_TOP_LEVEL_STMT_IDX, TaggedSymbolRef::normal(default_symbol_ref));
}

/// (local, (exported, legal_ident))
type JsonBindingNames = FxIndexMap<CompactStr, (CompactStr, bool)>;

/// Turns the top-level keys of a JSON object into declarations and exports. Returns `None` and
/// leaves the program unchanged if the JSON value is not an object.
///
/// `json_exports_bytes` estimates what this allocates. Update it if this allocates more.
fn json_object_to_exports(
  ecma_ast: &mut EcmaAst,
  is_default_only_json: bool,
) -> Option<JsonBindingNames> {
  let mut declaration_binding_names = JsonBindingNames::default();
  // SAFETY: The export declarations use the program allocator and its existing properties.
  let transformed = unsafe { ecma_ast.program_cell_mut() }.with_mut(|fields| {
    let mut index_map = FxIndexMap::default();
    let ast_builder = AstBuilder::from_program(fields.allocator, fields.program);
    let program = fields.program;
    let Some(ast::Statement::ExpressionStatement(stmt)) = program.body.first() else {
      unreachable!()
    };
    if !matches!(stmt.expression.without_parentheses(), Expression::ObjectExpression(_)) {
      return false;
    }
    // Take the single-statement body by value; this leaves `program.body` empty.
    let Some(ast::Statement::ExpressionStatement(stmt)) =
      program.body.take_in(&ast_builder.allocator()).into_iter().next()
    else {
      unreachable!();
    };
    let Expression::ObjectExpression(mut obj_expr) =
      into_without_parentheses(stmt.unbox().expression)
    else {
      unreachable!();
    };

    // convert {"a": "b", "c": "d"} to
    // {"a": b, "c": d}
    // and collect related info
    for property in &mut obj_expr.properties {
      match property {
        ast::ObjectPropertyKind::ObjectProperty(property) => {
          let key = property.key.static_name().expect("should be static name");
          // JSON and `transform_ast` hooks can supply keys with lone surrogates. An export name
          // can't contain one, so such a key stays only on the default export.
          let Some(key) = key.into_cow_str() else {
            continue;
          };
          if key.is_empty() {
            continue;
          }
          let legitimized_ident =
            legitimize_json_local_binding_name(&key, &declaration_binding_names);

          let is_legal_ident = legitimized_ident.as_str() == key;

          declaration_binding_names
            .insert(legitimized_ident.clone(), (CompactStr::new(&key), is_legal_ident));

          let value = std::mem::replace(
            &mut property.value,
            Expression::new_id_ref_expr(SPAN, legitimized_ident.as_str(), &ast_builder),
          );
          // TODO(shulaoda): Waiting for oxc transform to support the ES feature `ShorthandProperties`.
          if key == "__proto__" {
            property.key.replace_with(|key| match key {
              ast::PropertyKey::StaticStringLiteral(literal) => {
                ast::PropertyKey::StringLiteral(literal)
              }
              ast::PropertyKey::StaticIdentifier(ident) => {
                ast::PropertyKey::new_string_literal(ident.span, "__proto__", None, &ast_builder)
              }
              key => key,
            });
          } else if is_legal_ident {
            property.shorthand = is_legal_ident;
            property.key = ast::PropertyKey::new_static_identifier(
              SPAN,
              oxc::ast::ast::Str::from_str_in(legitimized_ident.as_ref(), &ast_builder),
              &ast_builder,
            );
          }
          match index_map.entry(legitimized_ident) {
            Entry::Occupied(mut occ) => {
              *occ.get_mut() = value;
            }
            Entry::Vacant(vac) => {
              vac.insert(value);
            }
          }
        }
        ast::ObjectPropertyKind::MethodProperty(_) | ast::ObjectPropertyKind::SpreadProperty(_) => {
          unreachable!("JSON objects contain only data properties")
        }
      }
    }
    // recreate Json Module
    let stmts =
      index_map
        .into_iter()
        // declaration
        .map(|(local, v)| Statement::new_var_decl(local.as_str(), v, &ast_builder))
        // export default json module
        .chain(std::iter::once(Statement::new_export_default_stmt(
          Expression::ObjectExpression(obj_expr),
          &ast_builder,
        )))
        // Legacy bare `.json` imports expose top-level keys as named exports; spec JSON modules
        // (`with { type: 'json' }`) expose only `default`.
        .chain((!is_default_only_json).then(|| {
          Statement::new_export_named_stmt(declaration_binding_names.iter(), &ast_builder)
        }));
    program.body.extend(stmts);
    true
  });
  transformed.then_some(declaration_binding_names)
}

/// return true if the json is a ObjectExpression
fn json_object_expr_to_esm(link_staged: &mut LinkStage, module_idx: ModuleIdx) -> bool {
  let module = &mut link_staged.module_table[module_idx];
  let Module::Normal(module) = module else {
    return false;
  };
  let is_default_only_json = module.is_default_only_json_module();

  let ecma_ast = unique_lazy_ast(&mut link_staged.ast_table[module_idx]);
  let Some(declaration_binding_names) = json_object_to_exports(ecma_ast, is_default_only_json)
  else {
    return false;
  };
  let original_symbol_ref_db = std::mem::take(link_staged.symbols.local_db_mut(module_idx));
  // recreate semantic data
  let facade_symbol_reserve =
    facade_symbol_reserve(ecma_ast.program(), module.hmr_hot_ref.is_some());
  #[expect(clippy::cast_possible_truncation)]
  let scoping = ecma_ast.make_symbol_table_and_scope_tree_with_semantic_builder(
    SemanticBuilder::new().with_stats(Stats {
      nodes: declaration_binding_names.len().next_power_of_two() as u32,
      scopes: 1,
      symbols: declaration_binding_names.len() as u32 + facade_symbol_reserve,
      references: declaration_binding_names.len() as u32 * if is_default_only_json { 1 } else { 2 },
    }),
  );

  // update semantic data of module
  let root_scope_id = scoping.root_scope_id();
  let mut symbol_ref_db =
    SymbolRefDbForModule::new(scoping, module_idx, root_scope_id, facade_symbol_reserve);
  // Re-create facade symbols in the new scoping. The JSON module was re-parsed above,
  // producing a new Scoping with fresh symbol IDs, so old facade IDs are invalid.
  // We allocate new IDs by name and update the module's references.
  let mut recreate_facade = |old_ref: SymbolRef| -> SymbolRef {
    symbol_ref_db.create_facade_root_symbol_ref(original_symbol_ref_db.symbol_name(old_ref.symbol))
  };
  module.namespace_object_ref = recreate_facade(module.namespace_object_ref);
  module.default_export_ref = recreate_facade(module.default_export_ref);
  if let Some(hot_ref) = module.hmr_hot_ref {
    module.hmr_hot_ref = Some(recreate_facade(hot_ref));
  }
  let namespace_object_ref = module.namespace_object_ref;
  let default_export_ref = module.default_export_ref;

  // update module stmts info
  // clear stmt info, since we need to split `ObjectExpression` into multiple decl, the original stmt info is invalid.
  // preserve the first one, which is `NamespaceRef`
  let stmt_infos = &mut link_staged.stmt_infos[module_idx];
  let stmt_info = stmt_infos.drain(FIRST_TOP_LEVEL_STMT_IDX..);
  let mut all_declared_symbols =
    stmt_info.flat_map(|info| info.referenced_symbols).collect::<Vec<_>>();
  let mut json_property_symbols = is_default_only_json
    .then(|| FxHashMap::with_capacity_and_hasher(declaration_binding_names.len(), FxBuildHasher));
  for (local, (exported, _)) in &declaration_binding_names {
    let symbol_id =
      symbol_ref_db.scoping().get_root_binding(local.as_str().into()).expect("should have binding");
    let symbol_ref: SymbolRef = (module_idx, symbol_id).into();
    all_declared_symbols.push(SymbolOrMemberExprRef::from(symbol_ref));
    let stmt_info =
      StmtInfo::default().with_declared_symbols(smallvec![TaggedSymbolRef::normal(symbol_ref)]);
    stmt_infos.add_stmt_info(stmt_info);
    if let Some(json_props) = &mut json_property_symbols {
      json_props.insert(exported.clone(), symbol_ref);
    } else {
      module.named_exports.insert(
        exported.clone(),
        LocalExport { span: SPAN, referenced: symbol_ref, came_from_commonjs: false },
      );
    }
  }
  if let Some(json_props) = json_property_symbols {
    link_staged.metas[module_idx].json_property_symbols = Some(Box::new(json_props));
  }
  // declare default export statement
  let stmt_info = StmtInfo::default()
    .with_declared_symbols(smallvec![TaggedSymbolRef::normal(default_export_ref)])
    .with_referenced_symbols(all_declared_symbols.clone());

  stmt_infos.add_stmt_info(stmt_info);
  module.named_exports.insert(
    "default".into(),
    LocalExport { span: SPAN, referenced: default_export_ref, came_from_commonjs: false },
  );

  // declare namespace object statement
  module.exports_kind = ExportsKind::Esm;
  // For default-only JSON, leave `referenced_symbols` empty here: `create_exports_for_ecma_modules`
  // populates it from `canonical_exports` (`default`), and referencing `default_export_ref` before
  // `bind_imports_and_exports` would make `collect_non_splittable_json_defaults` treat the default
  // object as escaping even when the namespace is never used.
  let namespace_referenced_symbols =
    if is_default_only_json { Vec::new() } else { all_declared_symbols };
  stmt_infos.replace_namespace_stmt_info(
    StmtInfo::default()
      .with_declared_symbols(smallvec![TaggedSymbolRef::normal(namespace_object_ref)])
      .with_referenced_symbols(namespace_referenced_symbols),
  );

  link_staged.symbols.store_local_db(module_idx, symbol_ref_db);
  true
}

/// Removes the wrapper that `wrap_modules` created for an ESM JSON module, for any JSON root. A
/// JSON module declares only data, so no code can see a difference if it runs at load time. Call
/// this function before the JSON transform, which can replace the statement infos.
fn unwrap_json_module(link_staged: &mut LinkStage, module_idx: ModuleIdx) {
  let meta = &mut link_staged.metas[module_idx];
  if let Some(wrapper_stmt_idx) = meta.wrapper_stmt_info.take() {
    // The wrapper statement has no AST node, so an empty statement info removes it.
    *link_staged.stmt_infos[module_idx].get_mut(wrapper_stmt_idx) = StmtInfo::default();
  }
  meta.wrapper_ref = None;
  meta.import_defer_tracked_deps = None;
  meta.deferred_self_check = false;
  meta.set_wrap_kind(WrapKind::None);
}

#[cfg(test)]
mod tests {
  use rolldown_common::{JSON_WRAPPER_BYTES, parse_json_to_ecma_ast};
  use serde_json::{Map, Value};

  use super::{
    LazyExportWrap, json_exports_bytes, json_object_to_exports, replace_first_expr_stmt,
  };

  /// A name and the key at an index.
  type KeyShape = (&'static str, fn(usize) -> String);

  /// If the edit needs more than the estimate, the arena adds a chunk of twice its size. If it needs
  /// much less, the build reserves memory that it does not use.
  #[test]
  fn json_exports_estimate_matches_the_edit() {
    let key_shapes: [KeyShape; 8] = [
      ("short", |i| format!("k{i}")),
      ("identifier", |i| format!("someReadableIdentifier{i}")),
      // One byte more than a multiple of the arena alignment wastes the most padding.
      ("padded identifier", |i| format!("key{i:06}")),
      ("long identifier", |i| format!("{}{i}", "longIdentifier".repeat(15))),
      ("renamed", |i| format!("page.section.component.title.{i}")),
      ("starts with a digit", |i| format!("{i}")),
      ("long", |i| format!("{}{i}", "a-long-key-".repeat(20))),
      ("non-ASCII", |i| format!("标题 {i}")),
    ];
    for (shape, key) in key_shapes {
      for count in [1, 1000] {
        for is_default_only_json in [false, true] {
          let object = (0..count).map(|i| (key(i), Value::from(i))).collect::<Map<_, _>>();
          let mut ast = parse_json_to_ecma_ast(&Value::Object(object).to_string()).unwrap();
          let estimate = json_exports_bytes(&ast, is_default_only_json).unwrap();
          let before = ast.arena_used_bytes();
          assert!(json_object_to_exports(&mut ast, is_default_only_json).is_some());
          let edit = ast.arena_used_bytes() - before;
          let case = format!("{count} {shape} keys, default only: {is_default_only_json}");
          assert!(edit <= estimate, "{case}: the edit took {edit} bytes of {estimate}");
          // A few keys leave the constant part unused.
          if count == 1000 {
            assert!(edit >= estimate / 3 * 2, "{case}: the edit took only {edit} of {estimate}");
          }
        }
      }
    }
  }

  #[test]
  fn exports_of_a_large_file_with_few_keys_fit_without_a_copy() {
    let source = serde_json::json!({ "version": 1, "data": vec![0; 10_000] }).to_string();
    let ast = parse_json_to_ecma_ast(&source).unwrap();
    assert!(json_exports_bytes(&ast, false).unwrap() <= ast.arena_spare_bytes());
  }

  #[test]
  fn json_wrapper_fits_the_reserved_bytes() {
    for wrap in [LazyExportWrap::CjsExport, LazyExportWrap::EsmDefault] {
      let mut ast = parse_json_to_ecma_ast("[1]").unwrap();
      assert!(json_exports_bytes(&ast, false).is_none(), "an array needs no room for exports");
      let before = ast.arena_used_bytes();
      replace_first_expr_stmt(&mut ast, wrap);
      let edit = ast.arena_used_bytes() - before;
      assert!(edit <= JSON_WRAPPER_BYTES, "the wrapper took {edit} bytes");
    }
  }
}
