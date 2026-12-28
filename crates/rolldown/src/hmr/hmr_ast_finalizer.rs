use oxc::allocator::GetAllocator;
use oxc::ast::ast::Str;
use oxc::{
  allocator::IntoIn,
  ast::ast::{
    self, BindingIdentifier, ExportDefaultDeclarationKind, Expression, IdentifierName,
    ObjectPropertyKind, Statement,
  },
  semantic::{IsGlobalReference, Scoping, SymbolId},
  span::{SPAN, Span},
};

use oxc::ast::builder::{AstBuilder, GetAstBuilder};
use rolldown_common::{
  ExportsKind, ExternalModule, ImportRecordIdx, ImportRecordMeta, IndexModules, Interop, Module,
  ModuleIdx, ModuleType, NormalModule, is_lazy_proxy,
};
use rolldown_ecmascript::CJS_REQUIRE_REF_STR;
use rolldown_ecmascript_utils::{
  ExpressionExt, ExpressionFactoryExt as _, ObjectPropertyKindFactoryExt as _,
  StatementFactoryExt as _,
};
use rolldown_utils::{
  ecmascript::{is_validate_identifier_name, property_access_str},
  indexmap::{FxIndexMap, FxIndexSet},
};
use rustc_hash::FxHashMap;
use std::fmt::Write as _;

use crate::hmr::utils::{HmrAstBuilder, MODULE_EXPORTS_NAME_FOR_ESM, create_request_lazy_call};

pub struct HmrAstFinalizer<'me, 'ast> {
  // Outside input
  pub ast_builder: AstBuilder<'ast>,
  pub modules: &'me IndexModules,
  pub module: &'me NormalModule,
  /// How the factory registers the module (`hmr_exports_kind`).
  pub exports_kind: rolldown_common::ExportsKind,
  pub use_pife_for_module_wrappers: bool,

  // --- Internal state
  /// For
  ///
  /// ```js
  /// import foo, { bar } from './foo.js';
  /// ```
  ///
  /// , assuming `foo` and `bar` have symbol id `1` and `2`, we will store mapping like:
  ///
  /// - 1 => "import_foo_1.default"
  /// - 2 => "import_foo_1.bar"
  ///
  /// `import_foo_1` is the binding name we gonna used to generate code like
  ///
  /// ```js
  /// const import_foo_1 = __rolldown_runtime__.loadExports('./foo.js');
  /// ```
  pub import_bindings: FxHashMap<SymbolId, String>,
  pub exports: oxc::allocator::Vec<'ast, ObjectPropertyKind<'ast>>,
  pub re_export_all_dependencies: FxIndexSet<ModuleIdx>,
  pub dependencies: FxIndexSet<ModuleIdx>,
  pub generated_load_exports_stmts: FxHashMap<ModuleIdx, ast::Statement<'ast>>,
  pub generated_static_import_infos: FxHashMap<ModuleIdx, String>,
  // We need to store the static import statements for external separately, so we could put them outside of the `try` block.
  pub generated_static_import_stmts_from_external: FxIndexMap<ModuleIdx, ast::Statement<'ast>>,
  pub named_exports: FxHashMap<Str<'ast>, NamedExport>,
}

impl<'ast> HmrAstFinalizer<'_, 'ast> {
  #[expect(clippy::too_many_lines)]
  pub fn handle_top_level_stmt(
    &mut self,
    program_body: &mut oxc::allocator::Vec<'ast, ast::Statement<'ast>>,
    node: ast::Statement<'ast>,
    scoping: &Scoping,
  ) {
    match node {
      ast::Statement::ImportDeclaration(import_decl) => {
        // Transform
        // ```js
        // import foo, { bar } from './foo.js';
        // console.log(foo, bar);
        // ```
        // to
        // ```js
        // const import_foo = __rolldown_runtime__.loadExports('./foo.js');
        // console.log(import_foo.default, import_foo.bar);
        // ```
        let rec_id = self.module.imports[&import_decl.node_id()];
        let rec = &self.module.import_records[rec_id];
        let Some(importee_idx) = rec.resolved_module else { return };
        let importee = &self.modules[importee_idx];
        self.dependencies.insert(importee_idx);
        let binding_name = self.ensure_static_import_info(importee_idx, rec_id).to_string();
        import_decl.specifiers.as_ref().inspect(|specifiers| {
          specifiers.iter().for_each(|spec| match spec {
            ast::ImportDeclarationSpecifier::ImportSpecifier(import_specifier) => {
              self.import_bindings.insert(
                import_specifier.local.symbol_id(),
                property_access_str(&binding_name, &import_specifier.imported.name()),
              );
            }
            ast::ImportDeclarationSpecifier::ImportDefaultSpecifier(import_default_specifier) => {
              self.import_bindings.insert(
                import_default_specifier.local.symbol_id(),
                format!("{binding_name}.default"),
              );
            }
            ast::ImportDeclarationSpecifier::ImportNamespaceSpecifier(
              import_namespace_specifier,
            ) => {
              self
                .import_bindings
                .insert(import_namespace_specifier.local.symbol_id(), binding_name.clone());
            }
          });
        });
        self.record_importee_binding(importee, &binding_name, import_decl.span);
      }
      ast::Statement::ExportFromDeclaration(decl) => {
        // export {} from '...'
        let rec_id = self.module.imports[&decl.node_id()];
        let rec = &self.module.import_records[rec_id];
        let Some(importee_idx) = rec.resolved_module else { return };
        let importee = &self.modules[importee_idx];
        self.dependencies.insert(importee_idx);
        let binding_name = self.ensure_static_import_info(importee_idx, rec_id).to_string();
        self.exports.extend(decl.specifiers.iter().map(|specifier| {
          ObjectPropertyKind::new_lazy_export_property(
            &specifier.exported.name(),
            match &specifier.local {
              ast::ModuleExportName::IdentifierName(ident) => {
                Expression::new_static_member_expression(
                  SPAN,
                  Expression::new_id_ref_expr(SPAN, &binding_name, &self.ast_builder),
                  ast::IdentifierName::new(SPAN, ident.name, &self.ast_builder),
                  false,
                  &self.ast_builder,
                )
              }
              ast::ModuleExportName::StringLiteral(str) => {
                Expression::new_computed_member_expression(
                  SPAN,
                  Expression::new_id_ref_expr(SPAN, &binding_name, &self.ast_builder),
                  ast::Expression::new_string_literal(SPAN, str.value, None, &self.ast_builder),
                  false,
                  &self.ast_builder,
                )
              }
              ast::ModuleExportName::IdentifierReference(_) => {
                unreachable!(
                  "ModuleExportName IdentifierReference is invalid in ExportFromDeclaration"
                )
              }
            },
            matches!(specifier.exported, ast::ModuleExportName::StringLiteral(_)),
            &self.ast_builder,
          )
        }));
        self.record_importee_binding(importee, &binding_name, decl.span);
      }
      ast::Statement::ExportDeclaration(decl) => {
        let declaration = decl.unbox().declaration;
        match &declaration {
          ast::Declaration::VariableDeclaration(var_decl) => {
            // export var foo = 1
            // export var { foo, bar } = { foo: 1, bar: 2 }
            self.exports.extend(var_decl.declarations.iter().flat_map(|decl| {
              decl.id.get_binding_identifiers().into_iter().map(|ident| {
                ObjectPropertyKind::new_lazy_export_property(
                  ident.name.as_str(),
                  Expression::new_identifier(SPAN, ident.name, &self.ast_builder),
                  false,
                  &self.ast_builder,
                )
              })
            }));
          }
          ast::Declaration::FunctionDeclaration(fn_decl) => {
            // export function foo() {}
            let id = fn_decl.id.as_ref().unwrap().name;
            self.exports.push(ObjectPropertyKind::new_lazy_export_property(
              id.as_str(),
              Expression::new_identifier(SPAN, id, &self.ast_builder),
              false,
              &self.ast_builder,
            ));
          }
          ast::Declaration::ClassDeclaration(cls_decl) => {
            // export class Foo {}
            let id = cls_decl.id.as_ref().unwrap().name;
            self.exports.push(ObjectPropertyKind::new_lazy_export_property(
              id.as_str(),
              Expression::new_identifier(SPAN, id, &self.ast_builder),
              false,
              &self.ast_builder,
            ));
          }
          _ => unreachable!("doesn't support ts now"),
        }
        program_body.push(ast::Statement::from(declaration));
      }
      ast::Statement::ExportNamedDeclaration(decl) => {
        // export { foo, bar as bar2 }
        decl.specifiers.iter().for_each(|specifier| {
          if let Some(symbol_id) = scoping.get_root_binding(specifier.local.name().into()) {
            self
              .named_exports
              .insert(specifier.exported.name(), NamedExport { local_binding: symbol_id });
          } else {
            // TODO: export undefined variable
          }
        });
      }
      ast::Statement::ExportDefaultDeclaration(decl) => match decl.unbox().declaration {
        ast::ExportDefaultDeclarationKind::FunctionDeclaration(mut function) => {
          if let Some(id) = &function.id {
            self.exports.push(ObjectPropertyKind::new_lazy_export_property(
              "default",
              Expression::new_identifier(SPAN, id.name, &self.ast_builder),
              false,
              &self.ast_builder,
            ));
          } else {
            function.id = Some(BindingIdentifier::new(SPAN, "__rolldown_default__", self));
            self.exports.push(ObjectPropertyKind::new_lazy_export_property(
              "default",
              Expression::new_identifier(SPAN, "__rolldown_default__", &self.ast_builder),
              false,
              &self.ast_builder,
            ));
          }
          program_body.push(ast::Statement::FunctionDeclaration(function));
        }
        ast::ExportDefaultDeclarationKind::ClassDeclaration(mut class) => {
          if let Some(id) = &class.id {
            self.exports.push(ObjectPropertyKind::new_lazy_export_property(
              "default",
              Expression::new_identifier(SPAN, id.name, &self.ast_builder),
              false,
              &self.ast_builder,
            ));
          } else {
            class.id = Some(BindingIdentifier::new(SPAN, "__rolldown_default__", self));
            self.exports.push(ObjectPropertyKind::new_lazy_export_property(
              "default",
              Expression::new_identifier(SPAN, "__rolldown_default__", &self.ast_builder),
              false,
              &self.ast_builder,
            ));
          }
          program_body.push(ast::Statement::ClassDeclaration(class));
        }
        expr @ ast::match_expression!(ExportDefaultDeclarationKind) => {
          let expr = expr.into_expression();
          // Transform `export default [expression]` => `var __rolldown_default__ = [expression]`
          program_body.push(Statement::new_var_decl("__rolldown_default__", expr, self));
          self.exports.push(ObjectPropertyKind::new_lazy_export_property(
            "default",
            Expression::new_identifier(SPAN, "__rolldown_default__", &self.ast_builder),
            false,
            &self.ast_builder,
          ));
        }
        _ => {
          unreachable!("Unexpected export default declaration kind");
        }
      },
      ast::Statement::ExportAllDeclaration(export_all_decl) => {
        let rec_id = self.module.imports[&export_all_decl.node_id()];
        let rec = &self.module.import_records[rec_id];
        let Some(importee_idx) = rec.resolved_module else { return };
        let importee = &self.modules[importee_idx];
        self.dependencies.insert(importee_idx);
        let binding_name = self.ensure_static_import_info(importee_idx, rec_id).to_string();
        // Only two of the three `export *` shapes refer to the importee binding by name:
        //
        //   export * from './dep.js'          // no binding. The copy, emitted in `exit_program`
        //                                     // before the body, reads `loadExports("dep.js")`
        //                                     // inline - a `var` here would be declared too late.
        //   export * from 'node:util'         // `__reExport(exports, import_node_util_24)`, where
        //                                     // the hoisted `import * as import_node_util_24` is
        //                                     // registered by this call.
        //   export * as ns from './dep.js'    // `ns: () => import_dep_20`.
        if export_all_decl.exported.is_some() || matches!(importee, Module::External(_)) {
          self.record_importee_binding(importee, &binding_name, export_all_decl.span);
        }
        if let Some(exported) = &export_all_decl.exported {
          // `export * as ns from './dep.js'` binds the importee's namespace object to a
          // single export name. It must not go through `__reExport`, which copies the
          // importee's own exports onto this module - that is `export * from './dep.js'`,
          // a different statement that happens to share this AST node.
          let exported_name = exported.name();
          self.exports.push(ObjectPropertyKind::new_lazy_export_property(
            &exported_name,
            Expression::new_id_ref_expr(SPAN, &binding_name, &self.ast_builder),
            !is_validate_identifier_name(&exported_name),
            &self.ast_builder,
          ));
        } else {
          self.re_export_all_dependencies.insert(importee_idx);
        }
      }
      ast::Statement::ExpressionStatement(stmt) if self.module.meta.has_lazy_export() => {
        self.export_lazy_value(program_body, stmt.unbox().expression);
      }
      // Every other statement is kept as-is. That's ordinary statements, which need no
      // rewriting, and also the TypeScript module declarations (`export =`, `export as
      // namespace`), which rolldown should have pre-processed away already - if one reaches
      // here something went wrong upstream, and keeping it beats panicking.
      node => {
        program_body.push(node);
      }
    }
  }

  pub fn ensure_static_import_info(
    &mut self,
    importee_idx: ModuleIdx,
    rec_id: ImportRecordIdx,
  ) -> &str {
    self.generated_static_import_infos.entry(importee_idx).or_insert_with(|| {
      hmr_import_binding_name(self.module.stable_id.as_str(), &self.modules[importee_idx], rec_id)
    })
  }

  /// A module with a lazy export (JSON, text, base64, data URL) is one expression statement: its
  /// value. The full build exports the value in `generate_lazy_export`, so the factory exports it
  /// in the same shape. CommonJS: `module.exports = <value>`. ESM: `var __rolldown_default__ =
  /// <value>`, exported as `default`, and each top-level key of a JSON object exported by name, as
  /// `json_object_expr_to_esm` does.
  fn export_lazy_value(
    &mut self,
    program_body: &mut oxc::allocator::Vec<'ast, ast::Statement<'ast>>,
    value: Expression<'ast>,
  ) {
    if self.exports_kind.is_commonjs() {
      // `module` in the source becomes the factory's local module object, so the new statement
      // names that local.
      program_body.push(Statement::new_module_exports_stmt(Self::cjs_module_name(), value, self));
      return;
    }
    if matches!(self.module.module_type, ModuleType::Json)
      && !self.module.is_default_only_json_module()
      && let Expression::ObjectExpression(object) = value.without_parentheses()
    {
      for property in &object.properties {
        let ast::ObjectPropertyKind::ObjectProperty(property) = property else {
          unreachable!("JSON objects contain only data properties")
        };
        // A key with broken Unicode, like half an emoji (`"\uD83D"`), can't be an export name. The
        // full build skips it too, so it stays only on the default export.
        let Some(key) =
          property.key.static_name().and_then(oxc::ast::StaticPropertyName::into_cow_str)
        else {
          continue;
        };
        if key.is_empty() || key == "default" {
          continue;
        }
        let export = ObjectPropertyKind::new_lazy_export_property(
          &key,
          Expression::new_computed_member_expression(
            SPAN,
            Expression::new_id_ref_expr(SPAN, "__rolldown_default__", &self.ast_builder),
            Expression::new_string_literal(SPAN, Str::from_str_in(&key, self), None, self),
            false,
            &self.ast_builder,
          ),
          !is_validate_identifier_name(&key),
          &self.ast_builder,
        );
        self.exports.push(export);
      }
    }
    program_body.push(Statement::new_var_decl("__rolldown_default__", value, self));
    self.exports.push(ObjectPropertyKind::new_lazy_export_property(
      "default",
      Expression::new_identifier(SPAN, "__rolldown_default__", &self.ast_builder),
      false,
      &self.ast_builder,
    ));
  }

  /// `__rolldown_runtime__.loadDataExportsForImport(id[, 1])`. The page registered the data module
  /// as CommonJS or ESM depending on its importers at the time, so the page picks the wrapping.
  fn load_data_exports_for_import_call(
    &self,
    importee: &NormalModule,
    is_node_mode: bool,
  ) -> Expression<'ast> {
    let mut arguments = oxc::allocator::Vec::from_value_in(
      ast::Argument::new_string_literal(
        SPAN,
        Str::from_str_in(&importee.stable_id, self),
        None,
        self,
      ),
      self,
    );
    if is_node_mode {
      arguments.push(ast::Argument::new_numeric_literal(SPAN, 1.0, None, self));
    }
    ast::Expression::new_call_expression(
      SPAN,
      Expression::new_member_access_expr("__rolldown_runtime__", "loadDataExportsForImport", self),
      None,
      arguments,
      false,
      self,
    )
  }

  /// Whether this module reads a CommonJS module the way Node does (`interop`).
  fn is_node_mode_import(&self) -> bool {
    matches!(self.module.interop(ExportsKind::CommonJs), Some(Interop::Node))
  }

  pub fn module_exports_name(&self) -> &'static str {
    if self.exports_kind.is_commonjs() { "module.exports" } else { MODULE_EXPORTS_NAME_FOR_ESM }
  }

  pub fn generate_runtime_module_register_for_hmr(
    &mut self,
    scoping: &Scoping,
  ) -> Vec<ast::Statement<'ast>> {
    let mut ret = vec![];
    if self.exports_kind == rolldown_common::ExportsKind::Esm {
      let binding_name_for_namespace_object_ref = self.module_exports_name();

      ret.extend(self.generate_declaration_of_module_namespace_object(
        binding_name_for_namespace_object_ref,
        scoping,
      ));
    }
    ret.push(self.create_register_module_stmt());

    ret
  }

  pub fn rewrite_hot_accept_call_deps(&self, call_expr: &mut ast::CallExpression<'ast>) {
    crate::hmr::utils::rewrite_hot_accept_deps(
      call_expr,
      self.module,
      self.modules,
      &self.ast_builder,
    );
  }

  pub fn rewrite_import_meta_hot(&self, expr: &mut ast::Expression<'ast>) {
    if expr.is_import_meta_hot() {
      let hot_name = format!("hot_{}", self.module.repr_name);
      *expr = Expression::new_id_ref_expr(SPAN, &hot_name, self);
    }
  }

  /// Bind the importee's namespace object to `binding_name`, whatever brought the importee in -
  /// a plain import or any of the three re-export forms. All of them read the binding the same
  /// way afterwards, so they must all obtain it the same way.
  ///
  /// Only normal modules can come from the dev runtime registry: it holds the modules this build
  /// wrapped, and an external is by definition not one of them. `loadExports` on an external id
  /// finds nothing, warns, and returns `{}` - so an external has to keep a real import statement
  /// and let the host resolve it. That statement goes to
  /// `generated_static_import_stmts_from_external`, which is emitted outside the wrapper.
  fn record_importee_binding(&mut self, importee: &Module, binding_name: &str, span: Span) {
    match importee {
      Module::Normal(importee) => self.create_load_exports_call_stmt(importee, binding_name, span),
      Module::External(importee) => {
        self.create_static_import_stmt_from_external_module(importee, binding_name, span);
      }
    }
  }

  /// Takes a `&NormalModule` rather than a `&Module` on purpose: asking the registry for an
  /// external is the defect this pairing exists to prevent, so it should not be expressible.
  fn create_load_exports_call_stmt(
    &mut self,
    importee: &NormalModule,
    binding_name: &str,
    span: Span,
  ) {
    if self.generated_load_exports_stmts.contains_key(&importee.idx) {
      return;
    }

    let init = if importee.meta.has_lazy_export() {
      self.load_data_exports_for_import_call(importee, self.is_node_mode_import())
    } else {
      // Use stable module ID for consistent runtime lookup
      let id = importee.stable_id.as_ref();
      let call_expr = Expression::new_call_with_arg(
        Expression::new_member_access_expr("__rolldown_runtime__", "loadExports", self),
        ast::Expression::new_string_literal(SPAN, Str::from_str_in(id, self), None, self),
        false,
        self,
      );
      Expression::new_to_esm_call_with_interop(
        "__rolldown_runtime__.__toESM",
        call_expr,
        self.module.interop(importee.exports_kind),
        self,
      )
    };

    // var [binding_name] = [the importee's exports, wrapped as this module reads them];
    let stmt = Statement::new_variable_declaration(
      span,
      ast::VariableDeclarationKind::Var,
      [ast::VariableDeclarator::new(
        SPAN,
        ast::BindingPattern::new_binding_identifier(
          SPAN,
          Str::from_str_in(binding_name, self),
          self,
        ),
        None,
        Some(init),
        false,
        self,
      )],
      false,
      self,
    );
    self.generated_load_exports_stmts.insert(importee.idx, stmt);
  }

  fn create_static_import_stmt_from_external_module(
    &mut self,
    importee: &ExternalModule,
    binding_name: &str,
    _span: Span,
  ) {
    if self.generated_static_import_stmts_from_external.contains_key(&importee.idx) {
      return;
    }

    let module_request = &importee.id;

    // import * as [binding_name] from 'external';
    let stmt = Statement::new_import_star_stmt(module_request, binding_name, self);

    self.generated_static_import_stmts_from_external.insert(importee.idx, stmt);
  }

  /// `__rolldown_runtime__.__reExport(<this module's exports>, <the importee's namespace>)` for one `export * from`
  pub fn create_re_export_call_stmt(&self, importee: &Module) -> Statement<'ast> {
    let source = match importee {
      Module::Normal(importee) if importee.meta.has_lazy_export() => {
        self.load_data_exports_for_import_call(importee, self.is_node_mode_import())
      }
      Module::Normal(importee) => {
        let load_exports_call = Expression::new_call_with_arg(
          Expression::new_member_access_expr("__rolldown_runtime__", "loadExports", self),
          ast::Expression::new_string_literal(
            SPAN,
            Str::from_str_in(importee.stable_id.as_ref(), self),
            None,
            self,
          ),
          false,
          self,
        );
        Expression::new_to_esm_call_with_interop(
          "__rolldown_runtime__.__toESM",
          load_exports_call,
          self.module.interop(importee.exports_kind),
          self,
        )
      }
      Module::External(_) => Expression::new_id_ref_expr(
        SPAN,
        &self.generated_static_import_infos[&importee.idx()],
        self,
      ),
    };

    let self_exports = self.module_exports_name();

    let call_expr = ast::Expression::new_call_expression(
      SPAN,
      Expression::new_member_access_expr("__rolldown_runtime__", "__reExport", self),
      None,
      oxc::allocator::Vec::from_iter_in(
        [
          ast::Argument::from(Expression::new_id_ref_expr(SPAN, self_exports, self)),
          ast::Argument::from(source),
        ],
        self,
      ),
      false,
      self,
    );

    ast::Statement::new_expression_statement(SPAN, call_expr, self)
  }

  fn generate_declaration_of_module_namespace_object(
    &mut self,
    binding_name_for_namespace_object_ref: &str,
    scoping: &Scoping,
  ) -> Vec<ast::Statement<'ast>> {
    // construct `{ prop_name: () => returned, ... }`
    let mut arg_obj_expr = ast::ObjectExpression::boxed(
      SPAN,
      oxc::allocator::Vec::with_capacity_in(self.exports.len(), self),
      self,
    );
    arg_obj_expr.properties.extend(self.exports.drain(..));
    arg_obj_expr.properties.extend(self.named_exports.iter().map(|(exported, named_export)| {
      let expr = if let Some(local_binding) = self.import_bindings.get(&named_export.local_binding)
      {
        Expression::new_id_ref_expr(SPAN, local_binding, self)
      } else {
        let name = scoping.symbol_name(named_export.local_binding);
        Expression::new_id_ref_expr(SPAN, name, self)
      };
      // Use computed property syntax for non-identifier export names (e.g., 'a-b')
      let computed = !is_validate_identifier_name(exported.as_str());
      ObjectPropertyKind::new_lazy_export_property(exported, expr, computed, self)
    }));

    // The call is `__exportAll({ prop_name: () => returned, ... })`. For a module with
    // `export * from`, the call is `__exportAll({ ... }, 2)`. `__exportAll` creates an object
    // that accepts no new properties. Later, `__reExport` adds the exports of each
    // `export * from` source to this object. The flag `2` keeps the object open (it accepts new
    // properties).
    // See internal-docs/runtime-helpers/implementation.md
    let obj_arg =
      ast::Argument::ObjectExpression(arg_obj_expr.into_in(self.ast_builder.allocator()));
    let args = if self.re_export_all_dependencies.is_empty() {
      oxc::allocator::Vec::from_iter_in([obj_arg], self)
    } else {
      let open_flag = ast::Argument::new_numeric_literal(SPAN, 2.0, None, self);
      oxc::allocator::Vec::from_iter_in([obj_arg, open_flag], self)
    };
    let export_call_expr = ast::Expression::new_call_expression(
      SPAN,
      Expression::new_identifier(SPAN, "__rolldown_runtime__.__exportAll", self),
      None,
      args,
      false,
      self,
    );

    // construct `var [binding_name_for_namespace_object_ref] = __exportAll({ prop_name: () => returned, ... })`
    let decl_stmt =
      Statement::new_var_decl(binding_name_for_namespace_object_ref, export_call_expr, self);
    vec![decl_stmt]
  }

  // Rewrite `import(...)` to sensible form.
  pub fn try_rewrite_dynamic_import(&self, it: &mut ast::Expression<'ast>) {
    let ast::Expression::ImportExpression(import_expr) = it else {
      return;
    };

    let Some(rec_idx) = self.module.imports.get(&import_expr.node_id()) else {
      return;
    };

    let Some(importee_idx) = self.module.import_records[*rec_idx].resolved_module else {
      return;
    };

    let Module::Normal(importee) = &self.modules[importee_idx] else {
      // Not a normal module, skip
      return;
    };

    let is_node_mode = self.module.should_consider_node_esm_spec_for_dynamic_import();

    // TODO: hyf0 should switch to a more robust way to identify lazy proxy modules
    if is_lazy_proxy(&importee.id) {
      *it = create_request_lazy_call(&importee.stable_id, is_node_mode, self);
      return;
    }

    // The target is not a static dep, so the payload that carries this module does not carry
    // it, and the client may not have it. `loadDynamic` pulls it from the server when needed,
    // runs it, and resolves to its exports.
    // See internal-docs/hmr/design.md, "Plain `import()` in a factory".
    let importee_id = ast::Expression::new_string_literal(
      SPAN,
      Str::from_str_in(&importee.stable_id, self),
      None,
      self,
    );
    let load_dynamic_call = Expression::new_call_with_arg(
      Expression::new_member_access_expr("__rolldown_runtime__", "loadDynamic", self),
      importee_id,
      false,
      self,
    );

    if importee.meta.has_lazy_export() {
      // `loadDynamic(id).then(() => loadDataExportsForImport(id[, 1]))`
      let data_exports = self.load_data_exports_for_import_call(importee, is_node_mode);
      *it = Expression::new_callee_then_call(load_dynamic_call, data_exports, self);
      return;
    }

    if !importee.exports_kind.is_commonjs() {
      *it = load_dynamic_call;
      return;
    }

    // `__rolldown_runtime__.loadDynamic('./foo.js').then(() => __rolldown_runtime__.__toESM(__rolldown_runtime__.loadExports('./foo.js')[, 1]))`
    let load_exports_call_expr = Expression::new_call_with_arg(
      Expression::new_member_access_expr("__rolldown_runtime__", "loadExports", self),
      ast::Expression::new_string_literal(
        SPAN,
        Str::from_str_in(&importee.stable_id, self),
        None,
        self,
      ),
      false,
      self,
    );
    let to_esm_call_expr = Expression::new_to_esm_wrapper(
      Expression::new_identifier(SPAN, "__rolldown_runtime__.__toESM", self),
      load_exports_call_expr,
      is_node_mode,
      self,
    );
    *it = ast::Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        load_dynamic_call,
        IdentifierName::new(SPAN, "then", self),
        false,
        self,
      ),
      None,
      [ast::Argument::from(Expression::new_arrow_returning(to_esm_call_expr, self))],
      false,
      self,
    );
  }

  pub fn try_rewrite_require(
    &self,
    it: &mut ast::Expression<'ast>,
    ctx: &oxc_traverse::TraverseCtx<'ast, ()>,
  ) {
    let scoping = ctx.scoping();

    // Rewrite standalone `require` to `__rolldown_runtime__.loadExports`
    if let Some(id_ref) = it.as_identifier()
      && id_ref.name == CJS_REQUIRE_REF_STR
      && id_ref.is_global_reference(scoping)
      && !ctx.parent().is_call_expression()
    {
      *it = Expression::new_member_access_expr("__rolldown_runtime__", "loadExports", self);
    }

    // Rewrite `require(...)` to `(require_xxx(), __rolldown_runtime__.loadExports())` or keep it as is for external module importee.
    let ast::Expression::CallExpression(call_expr) = it else {
      return;
    };

    if !call_expr
      .callee
      .as_identifier()
      .is_some_and(|id| id.name == CJS_REQUIRE_REF_STR && id.is_global_reference(scoping))
    {
      return;
    }

    let Some(rec_idx) = self.module.imports.get(&call_expr.node_id()) else {
      return;
    };

    let rec = &self.module.import_records[*rec_idx];
    let Some(importee_idx) = rec.resolved_module else {
      return;
    };

    let Module::Normal(importee) = &self.modules[importee_idx] else {
      // Not a normal module, skip
      return;
    };

    if rec.meta.contains(ImportRecordMeta::IsRequireUnused) {
      *it = self.make_init_module_call(&self.modules[importee_idx]);
      return;
    }

    // Use stable module ID for consistent runtime lookup
    let load_exports_call = Expression::new_call_with_arg(
      Expression::new_member_access_expr("__rolldown_runtime__", "loadExports", self),
      ast::Expression::new_string_literal(
        SPAN,
        Str::from_str_in(&importee.stable_id, self),
        None,
        self,
      ),
      false,
      self,
    );

    let load_exports_expr = if importee.meta.has_lazy_export() {
      // The page registered the data module as CommonJS or ESM depending on its importers at the
      // time, so the page picks the wrapping.
      Expression::new_call_with_arg(
        Expression::new_member_access_expr(
          "__rolldown_runtime__",
          "loadDataExportsForRequire",
          self,
        ),
        ast::Expression::new_string_literal(
          SPAN,
          Str::from_str_in(&importee.stable_id, self),
          None,
          self,
        ),
        false,
        self,
      )
    } else if importee.exports_kind.is_commonjs() {
      // A CommonJS importee registers `module.exports`, so `loadExports(id)` is the value.
      load_exports_call
    } else if rec.meta.contains(ImportRecordMeta::JsonModule) {
      // Vite-mode JSON: ESM-wrapped at runtime, unwrap to the JSON value.
      let to_commonjs_call = Expression::new_call_with_arg(
        Expression::new_member_access_expr("__rolldown_runtime__", "__toCommonJS", self),
        load_exports_call,
        false,
        self,
      );
      Expression::new_static_member_expression(
        SPAN,
        to_commonjs_call,
        IdentifierName::new(SPAN, "default", self),
        false,
        self,
      )
    } else {
      Expression::new_call_with_arg(
        Expression::new_member_access_expr("__rolldown_runtime__", "__toCommonJS", self),
        load_exports_call,
        false,
        self,
      )
    };

    // `require` is a static record and an execution point: init through the one
    // registry gate — a resident module short-circuits, a carried factory runs.
    // Turn `require('./foo.js')` into
    // `(__rolldown_runtime__.initModule('./foo.js'), __rolldown_runtime__.loadExports('./foo.js'))`
    *it = Expression::new_seq_in_parens(
      self.make_init_module_call(&self.modules[importee_idx]),
      load_exports_expr,
      self,
    );
  }

  /// `__rolldown_runtime__.initModule("<stable id>")`
  pub fn make_init_module_call(&self, module: &Module) -> ast::Expression<'ast> {
    Expression::new_call_with_arg(
      Expression::new_member_access_expr("__rolldown_runtime__", "initModule", self),
      ast::Expression::new_string_literal(
        SPAN,
        Str::from_str_in(module.stable_id(), self),
        None,
        self,
      ),
      false,
      self,
    )
  }
}

impl<'ast> GetAstBuilder<'ast> for HmrAstFinalizer<'_, 'ast> {
  type Builder = AstBuilder<'ast>;

  #[inline]
  fn builder(&self) -> &AstBuilder<'ast> {
    &self.ast_builder
  }
}

impl<'ast> GetAllocator<'ast> for HmrAstFinalizer<'_, 'ast> {
  #[inline]
  fn allocator(&self) -> &'ast oxc::allocator::Allocator {
    self.ast_builder.allocator()
  }
}

pub struct NamedExport {
  pub local_binding: SymbolId,
}

/// The name that holds an importee's namespace in an HMR factory.
///
/// The name must not depend on the module's place in the payload, because the same factory
/// code goes into many payloads:
///
/// - A normal importee is a `var` inside the importer's factory. The map that calls this is
///   keyed by importee, so the first record id alone keeps the name unique there.
/// - An external importee is an `import * as` at the payload top level, which all modules of
///   the payload share. So its name also holds the importer's stable id, escaped with no `_`,
///   so the first `_` ends it. The `import$` prefix keeps it apart from the `var` names.
fn hmr_import_binding_name(
  importer_stable_id: &str,
  importee: &Module,
  rec_id: ImportRecordIdx,
) -> String {
  match importee {
    Module::Normal(_) => format!("import_{}_{}", importee.repr_name(), rec_id.raw()),
    Module::External(_) => {
      external_import_binding_name(importer_stable_id, rec_id.raw(), importee.repr_name())
    }
  }
}

/// `import$<escaped importer id>_<rec>_<importee repr>`. The escape keeps ASCII letters and
/// digits and writes every other byte as `$` plus two hex digits. `$` itself is escaped too,
/// so two different importer ids never give the same text.
fn external_import_binding_name(importer_stable_id: &str, rec: u32, importee_repr: &str) -> String {
  let mut name = String::from("import$");
  for byte in importer_stable_id.bytes() {
    if byte.is_ascii_alphanumeric() {
      name.push(char::from(byte));
    } else {
      write!(name, "${byte:02x}").unwrap();
    }
  }
  write!(name, "_{rec}_{importee_repr}").unwrap();
  name
}

#[cfg(test)]
mod tests {
  use super::external_import_binding_name;

  fn external_binding_name(importer: &str, rec: u32) -> String {
    external_import_binding_name(importer, rec, "react")
  }

  #[test]
  fn hmr_import_binding_name_escapes_the_importer_id() {
    assert_eq!(external_binding_name("src/a.js", 0), "import$src$2fa$2ejs_0_react");
    assert_eq!(external_binding_name("a_$b", 3), "import$a$5f$24b_3_react");
  }

  #[test]
  fn hmr_import_binding_name_is_unique_per_importer_and_record() {
    assert_ne!(external_binding_name("src/a.js", 12), external_binding_name("src/a1.js", 2));
    assert_ne!(external_binding_name("a$2e", 0), external_binding_name("a.", 0));
    assert_ne!(
      external_import_binding_name("a", 1, "b_2_c"),
      external_import_binding_name("a_1_b", 2, "c")
    );
  }
}
